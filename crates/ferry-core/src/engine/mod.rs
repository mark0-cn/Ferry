mod dispatch;
mod drag;
mod media;
mod recv;
mod sync;
use dispatch::*;
use drag::*;
use media::*;
use recv::*;
use sync::*;

use crate::clipboard::{self, ClipboardCommand, ClipboardEvent};
use crate::config::{Config, Relationship, TrustEntry};
use crate::crypto::Cipher;
use crate::device::DeviceInfo;
use crate::discovery::Discovery;
use crate::kvm::{self, InjectCmd, MouseButton};
use crate::protocol::{
    ClipFile, KvmEdge, Message, ScreenTileData, TilePayload, TransferKind, PROTOCOL_VERSION,
};
use crate::transport::{read_message, write_message};
use crate::winclip::WinClip;
use crate::{Error, Result};
use crossbeam_channel as xchan;
use mdns_sd::ServiceEvent;
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, SeekFrom};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use tokio::task::AbortHandle;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, Mutex};

const CHUNK_SIZE: usize = 64 * 1024;
const PROGRESS_STEP: u64 = 512 * 1024;
/// Folder-sync files larger than this skip the in-memory delta path and transfer
/// whole (delta reads both versions into RAM).
const DELTA_MAX_FILE: u64 = 512 * 1024 * 1024;
const RESUME_TIMEOUT: Duration = Duration::from_secs(30);

/// A command sent from the UI to the running engine.
#[derive(Debug, Clone)]
pub enum EngineCommand {
    /// Send these files to all connected peers.
    SendFiles(Vec<PathBuf>),
    /// Answer a pending trust request: `Some(relationship)` approves (as your own
    /// device or a contact), `None` rejects.
    SetTrust { id: String, name: String, relationship: Option<Relationship> },
    /// Change an already-trusted device's relationship (own device <-> contact).
    SetRelationship { id: String, relationship: Relationship },
    /// Cancel an in-progress outgoing transfer by id.
    CancelTransfer { id: u64 },
    /// Re-apply a clipboard-history entry to the local clipboard.
    CopyHistory { id: u64 },
    /// KVM layout changed in the UI; tell peers so they mirror the arrangement.
    SetKvmLayout { edge: KvmEdge },
    /// Enable/disable KVM at runtime (no restart). Only fully starts capture if the
    /// subsystem was created at startup; persisted so a restart keeps the choice.
    SetKvmEnabled { enabled: bool },
    /// Remote desktop: start/stop viewing a peer's screen, with stream params.
    ViewScreen {
        peer: String,
        on: bool,
        monitor: u32,
        fps: u8,
        max_w: u32,
        quality: u8,
        codec: u8,
    },
    /// Remote desktop: forward an input event to the peer we're controlling.
    RemoteInput { peer: String, input: RemoteInput },
}

/// A remote-desktop input event sent from the viewer to the controlled host.
#[derive(Debug, Clone)]
pub enum RemoteInput {
    MouseMove { x_norm: u16, y_norm: u16 },
    MouseButton { button: u8, down: bool },
    Wheel { dx: i16, dy: i16 },
    Key { vk: u16, down: bool },
    Text { text: String },
}

/// An event emitted by the engine for the UI to react to.
#[derive(Debug, Clone)]
pub enum EngineEvent {
    /// The set of connected peer names changed.
    Peers(Vec<String>),
    /// A file finished arriving from a peer.
    FileReceived {
        name: String,
        from: String,
        path: PathBuf,
    },
    /// A file finished sending to `peers` peer(s).
    FileSent { name: String, peers: usize },
    /// Live transfer progress; `label` encodes direction, file, and peer.
    Progress { id: u64, label: String, done: u64, total: u64 },
    /// An untrusted device wants to connect; the UI should approve or reject.
    TrustRequest { id: String, name: String },
    /// The trusted-device list changed: (id, name, relationship). For the UI to
    /// show/manage who's your own device vs a contact.
    TrustList(Vec<(String, String, Relationship)>),
    /// A clipboard item was shared (either direction); for the history list.
    History { id: u64, kind: String, preview: String },
    /// KVM status for the UI (active = currently bridging input).
    KvmStatus { active: bool, detail: String },
    /// KVM peer geometry advertised via `KvmHello` (for the layout editor).
    KvmPeerGeom { name: String, w: u32, h: u32 },
    /// KVM layout mirrored from the peer; the UI should set this edge.
    KvmLayout { edge: KvmEdge },
    /// Remote desktop: the host reported how many monitors it has.
    ScreenInfo { monitors: u32 },
    /// Remote desktop: a new frame began at these dimensions (re-alloc buffer).
    ScreenBegin { w: u32, h: u32 },
    /// Remote desktop: a decoded tile (RGBA) to composite at (x, y).
    ScreenTile { x: u32, y: u32, w: u32, h: u32, rgba: Vec<u8> },
    /// An informational notice.
    Notice(String),
    /// An error worth surfacing to the user.
    Error(String),
}

/// Handle the UI keeps to send commands into the engine.
pub struct EngineHandle {
    cmd_tx: mpsc::UnboundedSender<EngineCommand>,
}

impl EngineHandle {
    pub fn send_files(&self, paths: Vec<PathBuf>) {
        if !paths.is_empty() {
            let _ = self.cmd_tx.send(EngineCommand::SendFiles(paths));
        }
    }

    pub fn set_trust(&self, id: String, name: String, relationship: Option<Relationship>) {
        let _ = self.cmd_tx.send(EngineCommand::SetTrust { id, name, relationship });
    }

    /// Re-tag an already-trusted device (own device <-> contact).
    pub fn set_relationship(&self, id: String, relationship: Relationship) {
        let _ = self.cmd_tx.send(EngineCommand::SetRelationship { id, relationship });
    }

    pub fn cancel_transfer(&self, id: u64) {
        let _ = self.cmd_tx.send(EngineCommand::CancelTransfer { id });
    }

    pub fn copy_history(&self, id: u64) {
        let _ = self.cmd_tx.send(EngineCommand::CopyHistory { id });
    }

    pub fn set_kvm_layout(&self, edge: KvmEdge) {
        let _ = self.cmd_tx.send(EngineCommand::SetKvmLayout { edge });
    }

    /// Turn KVM on/off live (no restart). Persisted for next launch.
    pub fn set_kvm_enabled(&self, enabled: bool) {
        let _ = self.cmd_tx.send(EngineCommand::SetKvmEnabled { enabled });
    }

    /// Start or stop viewing `peer`'s screen (remote desktop) with stream params.
    pub fn view_screen(
        &self,
        peer: String,
        on: bool,
        monitor: u32,
        fps: u8,
        max_w: u32,
        quality: u8,
        codec: u8,
    ) {
        let _ = self.cmd_tx.send(EngineCommand::ViewScreen {
            peer,
            on,
            monitor,
            fps,
            max_w,
            quality,
            codec,
        });
    }

    /// Forward a remote-desktop input event to the peer being controlled.
    pub fn remote_input(&self, peer: String, input: RemoteInput) {
        let _ = self.cmd_tx.send(EngineCommand::RemoteInput { peer, input });
    }
}

/// Receiver the UI polls for engine events.
pub struct EngineEvents(xchan::Receiver<EngineEvent>);

impl EngineEvents {
    /// Block until the next event, or `None` once the engine has stopped.
    pub fn recv(&self) -> Option<EngineEvent> {
        self.0.recv().ok()
    }

    /// Non-blocking poll for the next event.
    pub fn try_recv(&self) -> Option<EngineEvent> {
        self.0.try_recv().ok()
    }
}

/// Pending resume handshakes for files we are sending on a connection:
/// transfer id -> oneshot that delivers the receiver's resume offset.
type ResumeMap = Arc<Mutex<HashMap<u64, oneshot::Sender<u64>>>>;

/// A request from the OS clipboard (on paste) to pull an offer's files now.
struct PullReq {
    peer_id: String,
    offer_id: u64,
    count: usize,
    reply: SyncSender<Vec<PathBuf>>,
}

/// Accumulates a clipboard pull's files until all have arrived, then replies.
struct ClipPending {
    expected: usize,
    got: Vec<PathBuf>,
    reply: SyncSender<Vec<PathBuf>>,
}

/// A clipboard-history entry's content, kept so it can be re-applied.
#[derive(Clone)]
enum HistoryContent {
    Text(String),
    Image { rgba: Vec<u8>, width: usize, height: usize },
}

struct HistoryItem {
    id: u64,
    content: HistoryContent,
}

/// KVM: a connected peer's advertised geometry/edge.
#[derive(Clone)]
struct KvmPeer {
    id: String,
    name: String,
    #[allow(dead_code)]
    edge: KvmEdge,
    w: u32,
    h: u32,
}

/// KVM source-side state (when we drive the shared cursor).
struct KvmSource {
    remote: bool,
    peer_id: Option<String>,
    entry_edge: KvmEdge,
    peer_w: i32,
    peer_h: i32,
    vx: i32,
    vy: i32,
}

/// A connected peer and the channels to talk to it.
struct PeerHandle {
    name: String,
    tx: mpsc::Sender<Message>,
    /// High-priority channel for KVM input (drained before bulk `tx`).
    input_tx: mpsc::Sender<Message>,
    pending_resume: ResumeMap,
}

/// State shared across all engine tasks.
struct Shared {
    cipher: Cipher,
    device: DeviceInfo,
    peers: Mutex<HashMap<String, PeerHandle>>,
    /// Discovered peer id -> last known socket addresses, for reconnecting.
    known_peers: Mutex<HashMap<String, Vec<SocketAddr>>>,
    /// Peer ids currently being dialed or connected (dedupe concurrent dials).
    dialing: Mutex<HashSet<String>>,
    clip_cmd_tx: xchan::Sender<ClipboardCommand>,
    evt_tx: xchan::Sender<EngineEvent>,
    download_dir: PathBuf,
    sync_dir: Option<PathBuf>,
    /// rel_path -> last known content hash, to break the folder-sync echo loop.
    sync_cache: Mutex<HashMap<String, [u8; 32]>>,
    next_id: AtomicU64,
    /// Sender side: offer id -> the local file paths we advertised.
    offered_files: Mutex<HashMap<u64, Vec<PathBuf>>>,
    /// Receiver side: offer id -> in-flight paste pull being assembled.
    pending_pulls: Mutex<HashMap<u64, ClipPending>>,
    /// The clipboard offer currently advertised locally (peer id, offer id, count).
    clip_current: Arc<std::sync::Mutex<Option<(String, u64, usize)>>>,
    /// Windows delayed-render clipboard owner (no-op elsewhere).
    winclip: WinClip,
    /// Trusted device ids (loaded from config, persisted on change).
    trusted: Mutex<HashSet<String>>,
    /// Trusted device id -> relationship (own device vs contact). Gates auto-sync.
    relationships: Mutex<HashMap<String, Relationship>>,
    /// Pending trust prompts: device id -> approval oneshot (None = deny).
    pending_trust: Mutex<HashMap<String, oneshot::Sender<Option<Relationship>>>>,
    /// Active outgoing transfers, for cancellation.
    active_sends: Mutex<HashMap<u64, AbortHandle>>,
    /// Recent clipboard items, for the history view.
    history: Mutex<Vec<HistoryItem>>,
    history_limit: usize,
    /// Folder-sync ignore rules (substring match on the relative path).
    sync_excludes: Vec<String>,
    /// Path to config.toml, for persisting trust changes.
    config_path: Option<PathBuf>,
    /// KVM: runtime enable flag — gates all KVM behavior, toggleable without restart.
    /// (Whether the capture/inject/dropzone subsystem exists is fixed at startup;
    /// check `kvm_capture.is_some()`.)
    kvm_active: Arc<AtomicBool>,
    /// KVM: which edge the neighbour sits on (relative to us).
    kvm_edge: Option<KvmEdge>,
    /// KVM: our screen size in pixels.
    kvm_screen: (i32, i32),
    /// KVM: local input injector (controlled side), present when enabled.
    kvm_inject: Option<kvm::inject::Injector>,
    /// Remote-desktop input injector (always present; gated per-connection).
    rd_inject: kvm::inject::Injector,
    /// Remote-desktop capture-thread stop flags, keyed by viewer peer id.
    screen_stops: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// KVM: input capture (source side), present when enabled.
    kvm_capture: Option<kvm::capture::Capture>,
    /// KVM: the connected peer's advertised geometry (from KvmHello).
    kvm_peer: Mutex<Option<KvmPeer>>,
    /// KVM: source-side state machine.
    kvm_source: std::sync::Mutex<KvmSource>,
    /// KVM: id of the peer currently controlling us (if any).
    kvm_controller: Mutex<Option<String>>,
    /// Cross-screen file drag: the edge drop-zone window (present when KVM on).
    dropzone: Option<crate::dragdrop::DropZone>,
    /// Cross-screen file drag: the drag currently being received (target side).
    pending_drag: Mutex<Option<PendingDrag>>,
}

/// Target-side state for the cross-screen drag the cursor is currently
/// carrying. On button release it's taken out and placed by an independent task
/// (so a following drag can't clobber one that's still staging).
struct PendingDrag {
    drag_id: u64,
    paths: Vec<PathBuf>,
}

type Ctx = Arc<Shared>;

/// In-progress file receive.
struct Recv {
    kind: TransferKind,
    name: String,
    /// Expected BLAKE3 of the whole file (from the offer).
    hash: [u8; 32],
    part: PathBuf,
    file: tokio::fs::File,
    hasher: blake3::Hasher,
    written: u64,
    last_progress: u64,
    size: u64,
}

/// The Ferry sync engine: discovery + secure transport + clipboard / file sync.
pub struct Engine {
    config: Config,
}

impl Engine {
    pub fn new(config: Config) -> Self {
        Self { config }
    }

    pub async fn run(
        self,
        mut cmd_rx: mpsc::UnboundedReceiver<EngineCommand>,
        evt_tx: xchan::Sender<EngineEvent>,
    ) -> Result<()> {
        let config = self.config;
        let device = DeviceInfo {
            id: config.device_id,
            name: config.device_name.clone(),
        };
        let self_id = device.id.to_string();

        let download_dir = config.download_dir.clone();
        std::fs::create_dir_all(&download_dir).ok();
        let sync_dir = config.sync_dir.clone();
        if let Some(dir) = &sync_dir {
            std::fs::create_dir_all(dir).ok();
        }

        let (mut clip_events, clip_cmd_tx) =
            clipboard::spawn(Duration::from_millis(config.clipboard_poll_ms))?;

        let listener = TcpListener::bind(("0.0.0.0", config.port)).await?;
        let bound_port = listener.local_addr()?.port();

        // Clipboard-paste (Windows delayed-render) plumbing.
        let _ = std::fs::remove_dir_all(download_dir.join(".ferryclip"));
        let clip_current: Arc<std::sync::Mutex<Option<(String, u64, usize)>>> =
            Arc::new(std::sync::Mutex::new(None));
        let (pull_req_tx, mut pull_req_rx) = mpsc::unbounded_channel::<PullReq>();
        let winclip = {
            let clip_current = clip_current.clone();
            WinClip::spawn(Box::new(move || {
                let Some((peer_id, offer_id, count)) = clip_current.lock().unwrap().clone() else {
                    return Vec::new();
                };
                let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel::<Vec<PathBuf>>(1);
                if pull_req_tx
                    .send(PullReq { peer_id, offer_id, count, reply: reply_tx })
                    .is_err()
                {
                    return Vec::new();
                }
                reply_rx
                    .recv_timeout(Duration::from_secs(60))
                    .unwrap_or_default()
            }))
        };

        let trusted: HashSet<String> = config.trusted.iter().map(|t| t.id.clone()).collect();
        let relationships: HashMap<String, Relationship> = config
            .trusted
            .iter()
            .map(|t| (t.id.clone(), t.relationship))
            .collect();
        let sync_excludes = config.sync_excludes.clone();
        let history_limit = config.history_limit.max(1);
        let config_path = Config::config_path().ok();

        let kvm_enabled = config.kvm_enabled && config.kvm_edge.is_some();
        let kvm_edge = config.kvm_edge;
        let kvm_screen = kvm::screen_size();
        let kvm_inject = if kvm_enabled {
            Some(kvm::inject::spawn())
        } else {
            None
        };
        // Remote-desktop injector: always available (input is gated on the host
        // actively streaming its screen, not on KVM being enabled).
        let rd_inject = kvm::inject::spawn();
        let (kvm_capture, mut kvm_cap_rx) = if kvm_enabled {
            let (cap, rx) = kvm::capture::spawn(kvm_edge.unwrap_or(KvmEdge::Left));
            (Some(cap), Some(rx))
        } else {
            (None, None)
        };
        // Cross-screen file drag: edge drop-zone, present when KVM is enabled.
        let (dropzone, mut drop_rx) = if kvm_enabled {
            let (dz, rx) = crate::dragdrop::spawn(kvm_edge.unwrap_or(KvmEdge::Left));
            (Some(dz), Some(rx))
        } else {
            (None, None)
        };

        let ctx: Ctx = Arc::new(Shared {
            cipher: Cipher::from_room(&config.room),
            device: device.clone(),
            peers: Mutex::new(HashMap::new()),
            known_peers: Mutex::new(HashMap::new()),
            dialing: Mutex::new(HashSet::new()),
            clip_cmd_tx,
            evt_tx,
            download_dir,
            sync_dir: sync_dir.clone(),
            sync_cache: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            offered_files: Mutex::new(HashMap::new()),
            pending_pulls: Mutex::new(HashMap::new()),
            clip_current,
            winclip,
            trusted: Mutex::new(trusted),
            relationships: Mutex::new(relationships),
            pending_trust: Mutex::new(HashMap::new()),
            active_sends: Mutex::new(HashMap::new()),
            history: Mutex::new(Vec::new()),
            history_limit,
            sync_excludes,
            config_path,
            kvm_active: Arc::new(AtomicBool::new(kvm_enabled)),
            kvm_edge,
            kvm_screen,
            kvm_inject,
            rd_inject,
            screen_stops: Mutex::new(HashMap::new()),
            kvm_capture,
            kvm_peer: Mutex::new(None),
            kvm_source: std::sync::Mutex::new(KvmSource {
                remote: false,
                peer_id: None,
                entry_edge: KvmEdge::Left,
                peer_w: 0,
                peer_h: 0,
                vx: 0,
                vy: 0,
            }),
            kvm_controller: Mutex::new(None),
            dropzone,
            pending_drag: Mutex::new(None),
        });

        tracing::info!(
            "Ferry listening on 0.0.0.0:{bound_port} as '{}' [{}], room '{}'",
            device.name,
            self_id,
            config.room
        );

        let discovery = Discovery::new()?;
        discovery.register(&device, bound_port)?;
        let browse_rx = discovery.browse()?;

        tokio::spawn(accept_loop(ctx.clone(), listener));
        tokio::spawn(dial_loop(ctx.clone(), browse_rx, self_id.clone()));
        tokio::spawn(reconnect_loop(ctx.clone(), self_id));
        tokio::spawn(control_loop(ctx.clone(), config.port.wrapping_add(1)));

        // Let the UI show an initial (empty) device list immediately.
        emit_peers(&ctx).await;

        let _ = ctx.evt_tx.send(EngineEvent::KvmStatus {
            active: false,
            detail: if kvm_enabled {
                format!("已启用（对端在 {:?}）", kvm_edge.unwrap_or(KvmEdge::Left))
            } else {
                "未启用".to_string()
            },
        });

        // Serve clipboard-paste pull requests coming from the OS clipboard.
        {
            let ctx = ctx.clone();
            tokio::spawn(async move {
                while let Some(req) = pull_req_rx.recv().await {
                    ctx.pending_pulls.lock().await.insert(
                        req.offer_id,
                        ClipPending { expected: req.count, got: Vec::new(), reply: req.reply },
                    );
                    let tx = ctx.peers.lock().await.get(&req.peer_id).map(|h| h.tx.clone());
                    let sent = match tx {
                        Some(tx) => tx.send(Message::ClipPull { id: req.offer_id }).await.is_ok(),
                        None => false,
                    };
                    if !sent {
                        if let Some(p) = ctx.pending_pulls.lock().await.remove(&req.offer_id) {
                            let _ = p.reply.send(Vec::new());
                        }
                    }
                }
            });
        }

        // Folder sync watcher, kept alive for the whole run.
        let mut _sync_watcher = None;
        if let Some(dir) = sync_dir {
            match setup_sync_watcher(ctx.clone(), dir.clone()) {
                Ok(watcher) => {
                    tracing::info!("folder sync watching {}", dir.display());
                    _sync_watcher = Some(watcher);
                }
                Err(e) => tracing::warn!("folder sync disabled: {e}"),
            }
        }

        // Surface the saved trusted-device list (with relationships) to the UI.
        emit_trust_list(&ctx).await;

        loop {
            tokio::select! {
                maybe_event = clip_events.recv() => match maybe_event {
                    Some(ClipboardEvent::LocalText { hash, text }) => {
                        record_history(&ctx, HistoryContent::Text(text.clone())).await;
                        let n = broadcast_self(&ctx, Message::ClipboardText { hash, text }).await;
                        tracing::info!("local text copy -> {n} own device(s)");
                    }
                    Some(ClipboardEvent::LocalImage { hash, width, height, rgba }) => {
                        match rgba_to_png(width as u32, height as u32, &rgba) {
                            Ok(png) => {
                                let msg = Message::ClipboardImage {
                                    hash,
                                    width: width as u32,
                                    height: height as u32,
                                    png,
                                };
                                let n = broadcast_self(&ctx, msg).await;
                                tracing::info!("local image copy ({width}x{height}) -> {n} own device(s)");
                                record_history(
                                    &ctx,
                                    HistoryContent::Image { rgba, width, height },
                                )
                                .await;
                            }
                            Err(e) => tracing::warn!("encode clipboard image: {e}"),
                        }
                    }
                    Some(ClipboardEvent::LocalFiles { paths }) => {
                        if !paths.is_empty() {
                            let id = ctx.next_id.fetch_add(1, Ordering::Relaxed);
                            let mut files = Vec::with_capacity(paths.len());
                            for p in &paths {
                                let size =
                                    tokio::fs::metadata(p).await.map(|m| m.len()).unwrap_or(0);
                                files.push(ClipFile { name: file_name(p), size });
                            }
                            ctx.offered_files.lock().await.insert(id, paths.clone());
                            let n = broadcast_self(&ctx, Message::ClipOffer { id, files }).await;
                            tracing::info!(
                                "copied {} file(s) -> clipboard offer to {n} peer(s)",
                                paths.len()
                            );
                        }
                    }
                    None => break,
                },
                maybe_cmd = cmd_rx.recv() => match maybe_cmd {
                    Some(EngineCommand::SendFiles(paths)) => {
                        spawn_sends(&ctx, paths);
                    }
                    Some(EngineCommand::SetKvmLayout { edge }) => {
                        broadcast(&ctx, Message::KvmLayout { edge }).await;
                    }
                    Some(EngineCommand::SetKvmEnabled { enabled }) => {
                        let changed = ctx.kvm_active.swap(enabled, Ordering::Relaxed) != enabled;
                        if changed {
                            // Persist so the choice survives a restart.
                            if ctx.config_path.is_some() {
                                if let Ok(mut cfg) = Config::load_or_create() {
                                    cfg.kvm_enabled = enabled;
                                    let _ = cfg.save();
                                }
                            }
                            if !enabled {
                                // Hand control back both ways and release held input.
                                let pid = {
                                    let mut s = ctx.kvm_source.lock().unwrap();
                                    let p = if s.remote { s.peer_id.clone() } else { None };
                                    s.remote = false;
                                    p
                                };
                                if let Some(cap) = &ctx.kvm_capture {
                                    cap.set_remote(false);
                                    cap.set_controlled(false);
                                }
                                if let Some(pid) = pid {
                                    send_input(&ctx, &pid, Message::KvmLeave).await;
                                }
                                if let Some(inj) = &ctx.kvm_inject {
                                    inj.send(InjectCmd::Leave);
                                }
                                *ctx.kvm_controller.lock().await = None;
                            }
                            advertise_kvm(&ctx, enabled).await;
                            // Enabling when the subsystem wasn't built at startup can't
                            // capture input until a restart (the choice is persisted).
                            if enabled && ctx.kvm_capture.is_none() {
                                let _ = ctx.evt_tx.send(EngineEvent::Notice(
                                    "KVM 已启用；本次需重启一次 Ferry 才能开始捕获输入，之后开关即时生效"
                                        .to_string(),
                                ));
                            }
                            if let Some(dz) = &ctx.dropzone {
                                let any = !ctx.peers.lock().await.is_empty();
                                dz.set_visible(enabled && any);
                            }
                            let edge = ctx.kvm_edge.unwrap_or(KvmEdge::Left);
                            let _ = ctx.evt_tx.send(EngineEvent::KvmStatus {
                                active: false,
                                detail: if enabled {
                                    format!("已启用（对端在 {edge:?}）")
                                } else {
                                    "已关闭".to_string()
                                },
                            });
                        }
                    }
                    Some(EngineCommand::ViewScreen { peer, on, monitor, fps, max_w, quality, codec }) => {
                        let msg = if on {
                            Message::ScreenStart { monitor, fps, max_w, quality, codec }
                        } else {
                            Message::ScreenStop
                        };
                        let tx = {
                            let map = ctx.peers.lock().await;
                            map.values().find(|h| h.name == peer).map(|h| h.tx.clone())
                        };
                        if let Some(tx) = tx {
                            let _ = tx.send(msg).await;
                        }
                    }
                    Some(EngineCommand::RemoteInput { peer, input }) => {
                        let msg = match input {
                            RemoteInput::MouseMove { x_norm, y_norm } => {
                                Message::ScreenMouseMove { x_norm, y_norm }
                            }
                            RemoteInput::MouseButton { button, down } => {
                                Message::ScreenMouseButton { button, down }
                            }
                            RemoteInput::Wheel { dx, dy } => Message::ScreenWheel { dx, dy },
                            RemoteInput::Key { vk, down } => Message::ScreenKey { vk, down },
                            RemoteInput::Text { text } => Message::ScreenText { text },
                        };
                        // Low-latency input channel, to the host we're viewing.
                        let tx = {
                            let map = ctx.peers.lock().await;
                            map.values().find(|h| h.name == peer).map(|h| h.input_tx.clone())
                        };
                        if let Some(tx) = tx {
                            let _ = tx.send(msg).await;
                        }
                    }
                    Some(EngineCommand::SetTrust { id, name, relationship }) => {
                        if let Some(tx) = ctx.pending_trust.lock().await.remove(&id) {
                            let _ = tx.send(relationship);
                        } else if let Some(rel) = relationship {
                            trust_device(&ctx, &id, &name, rel).await;
                        }
                    }
                    Some(EngineCommand::SetRelationship { id, relationship }) => {
                        set_relationship(&ctx, &id, relationship).await;
                    }
                    Some(EngineCommand::CancelTransfer { id }) => {
                        if let Some(handle) = ctx.active_sends.lock().await.remove(&id) {
                            handle.abort();
                        }
                        broadcast(&ctx, Message::FileCancel { id }).await;
                        let _ = ctx.evt_tx.send(EngineEvent::Notice(format!("已取消传输 #{id}")));
                    }
                    Some(EngineCommand::CopyHistory { id }) => {
                        let content = ctx
                            .history
                            .lock()
                            .await
                            .iter()
                            .find(|i| i.id == id)
                            .map(|i| i.content.clone());
                        match content {
                            Some(HistoryContent::Text(text)) => {
                                let hash = *blake3::hash(text.as_bytes()).as_bytes();
                                let _ = ctx
                                    .clip_cmd_tx
                                    .send(ClipboardCommand::ApplyText { hash, text });
                            }
                            Some(HistoryContent::Image { rgba, width, height }) => {
                                let hash = *blake3::hash(&rgba).as_bytes();
                                let _ = ctx.clip_cmd_tx.send(ClipboardCommand::ApplyImage {
                                    hash,
                                    width,
                                    height,
                                    rgba,
                                });
                            }
                            None => {}
                        }
                    }
                    None => break,
                },
                cap_ev = async {
                    match &mut kvm_cap_rx {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending::<Option<kvm::CaptureEvent>>().await,
                    }
                } => {
                    if let Some(ev) = cap_ev {
                        // Coalesce bursts of mouse motion. A mouse emits hundreds
                        // of tiny deltas per second; under any backlog they pile
                        // up in the capture channel. Merging a drained burst into
                        // a single move keeps the cursor on your hand and avoids a
                        // per-delta encrypt + flush storm. Non-motion events
                        // (clicks, keys, edge crossings) are flushed in order.
                        let mut acc = (0i32, 0i32);
                        let mut next = Some(ev);
                        loop {
                            match next.take() {
                                Some(kvm::CaptureEvent::Motion { dx, dy }) => {
                                    acc.0 += dx;
                                    acc.1 += dy;
                                }
                                Some(other) => {
                                    if acc != (0, 0) {
                                        handle_kvm_capture(
                                            &ctx,
                                            kvm::CaptureEvent::Motion { dx: acc.0, dy: acc.1 },
                                        )
                                        .await;
                                        acc = (0, 0);
                                    }
                                    handle_kvm_capture(&ctx, other).await;
                                }
                                None => {}
                            }
                            match kvm_cap_rx.as_mut().and_then(|rx| rx.try_recv().ok()) {
                                Some(e) => next = Some(e),
                                None => break,
                            }
                        }
                        if acc != (0, 0) {
                            handle_kvm_capture(
                                &ctx,
                                kvm::CaptureEvent::Motion { dx: acc.0, dy: acc.1 },
                            )
                            .await;
                        }
                    }
                }
                drop_ev = async {
                    match &mut drop_rx {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending::<Option<Vec<PathBuf>>>().await,
                    }
                } => {
                    if let Some(paths) = drop_ev {
                        if !paths.is_empty() {
                            start_drag_send(&ctx, paths).await;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// Spawn the engine on its own thread + runtime; returns handles for the UI.
pub fn start(config: Config) -> (EngineHandle, EngineEvents) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<EngineCommand>();
    let (evt_tx, evt_rx) = xchan::unbounded::<EngineEvent>();

    std::thread::Builder::new()
        .name("ferry-engine".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    tracing::error!("failed to build runtime: {e}");
                    return;
                }
            };
            if let Err(e) = rt.block_on(Engine::new(config).run(cmd_rx, evt_tx.clone())) {
                tracing::error!("engine stopped: {e}");
                let _ = evt_tx.send(EngineEvent::Error(format!("engine stopped: {e}")));
            }
        })
        .expect("spawn engine thread");

    (EngineHandle { cmd_tx }, EngineEvents(evt_rx))
}

pub(in crate::engine) async fn broadcast(ctx: &Ctx, msg: Message) -> usize {
    // Snapshot the senders so we don't hold the peers lock across `.await`.
    let senders: Vec<mpsc::Sender<Message>> = {
        let map = ctx.peers.lock().await;
        map.values().map(|h| h.tx.clone()).collect()
    };
    let n = senders.len();
    for tx in senders {
        let _ = tx.send(msg.clone()).await;
    }
    n
}

pub(in crate::engine) async fn emit_peers(ctx: &Ctx) {
    let names: Vec<String> = ctx
        .peers
        .lock()
        .await
        .values()
        .map(|h| h.name.clone())
        .collect();
    // Show the cross-screen drag strip only while a peer is connected and KVM is on.
    if let Some(dz) = &ctx.dropzone {
        dz.set_visible(!names.is_empty() && ctx.kvm_active.load(Ordering::Relaxed));
    }
    let _ = ctx.evt_tx.send(EngineEvent::Peers(names));
}

/// Send a KVM input message to a peer via its high-priority input channel.
pub(in crate::engine) async fn send_input(ctx: &Ctx, peer_id: &str, msg: Message) {
    let tx = ctx.peers.lock().await.get(peer_id).map(|h| h.input_tx.clone());
    if let Some(tx) = tx {
        let _ = tx.send(msg).await;
    }
}

/// Whether the virtual cursor has crossed back out through its entry edge.
pub(in crate::engine) fn at_return_edge(entry: KvmEdge, vx: i32, vy: i32, w: i32, h: i32, dx: i32, dy: i32) -> bool {
    match entry {
        KvmEdge::Left => vx <= 0 && dx < 0,
        KvmEdge::Right => vx >= w - 1 && dx > 0,
        KvmEdge::Top => vy <= 0 && dy < 0,
        KvmEdge::Bottom => vy >= h - 1 && dy > 0,
    }
}

/// Drive the source-side state machine from a captured local input event.
/// Advertise our KVM capability (or its withdrawal) to all connected peers.
pub(in crate::engine) async fn advertise_kvm(ctx: &Ctx, enabled: bool) {
    let edge = ctx.kvm_edge.unwrap_or(KvmEdge::Left);
    let (w, h) = ctx.kvm_screen;
    broadcast(
        ctx,
        Message::KvmHello {
            enabled,
            edge,
            screen_w: w.max(0) as u32,
            screen_h: h.max(0) as u32,
        },
    )
    .await;
}

pub(in crate::engine) async fn handle_kvm_capture(ctx: &Ctx, ev: kvm::CaptureEvent) {
    if !ctx.kvm_active.load(Ordering::Relaxed) {
        return; // KVM toggled off at runtime — ignore captured input.
    }
    use kvm::CaptureEvent as CE;
    match ev {
        CE::EdgeHit { y_norm } => {
            if ctx.kvm_source.lock().unwrap().remote {
                return;
            }
            let Some(peer) = ctx.kvm_peer.lock().await.clone() else {
                return;
            };
            let entry_edge = ctx.kvm_edge.unwrap_or(KvmEdge::Left).opposite();
            let pw = peer.w as i32;
            let ph = peer.h as i32;
            let (vx, vy) = kvm::entry_point(entry_edge, y_norm, pw, ph);
            {
                let mut s = ctx.kvm_source.lock().unwrap();
                s.remote = true;
                s.peer_id = Some(peer.id.clone());
                s.entry_edge = entry_edge;
                s.peer_w = pw;
                s.peer_h = ph;
                s.vx = vx;
                s.vy = vy;
            }
            if let Some(cap) = &ctx.kvm_capture {
                cap.set_remote(true);
            }
            send_input(ctx, &peer.id, Message::KvmEnter { y_norm }).await;
            let _ = ctx.evt_tx.send(EngineEvent::KvmStatus {
                active: true,
                detail: format!("控制 {}", peer.name),
            });
            // Crossed while holding the button → a file drag is in flight; cancel
            // our local drag so the file doesn't cling to the cursor on return.
            if lbutton_held() {
                cancel_local_drag();
            }
        }
        CE::Motion { dx, dy } => {
            let (peer_id, leave) = {
                let mut s = ctx.kvm_source.lock().unwrap();
                if !s.remote {
                    return;
                }
                s.vx = (s.vx + dx).clamp(0, (s.peer_w - 1).max(0));
                s.vy = (s.vy + dy).clamp(0, (s.peer_h - 1).max(0));
                let leave = at_return_edge(s.entry_edge, s.vx, s.vy, s.peer_w, s.peer_h, dx, dy);
                (s.peer_id.clone(), leave)
            };
            let Some(pid) = peer_id else { return };
            if leave {
                ctx.kvm_source.lock().unwrap().remote = false;
                if let Some(cap) = &ctx.kvm_capture {
                    cap.set_remote(false);
                }
                send_input(ctx, &pid, Message::KvmLeave).await;
                let _ = ctx.evt_tx.send(EngineEvent::KvmStatus {
                    active: false,
                    detail: "空闲".to_string(),
                });
            } else {
                send_input(ctx, &pid, Message::KvmMouseMove { dx, dy }).await;
            }
        }
        CE::Button { button, down } => {
            if let Some(pid) = source_peer_if_remote(ctx) {
                send_input(ctx, &pid, Message::KvmMouseButton { button: button.to_u8(), down }).await;
            }
        }
        CE::Wheel { dx, dy } => {
            if let Some(pid) = source_peer_if_remote(ctx) {
                send_input(ctx, &pid, Message::KvmWheel { dx, dy }).await;
            }
        }
        CE::Key { scancode, extended, down } => {
            if let Some(pid) = source_peer_if_remote(ctx) {
                send_input(ctx, &pid, Message::KvmKey { scancode, extended, down }).await;
            }
        }
        CE::LocalActivity => {
            // We are being controlled and the user used our own devices: seize back.
            let controller = ctx.kvm_controller.lock().await.clone();
            if let Some(pid) = controller {
                *ctx.kvm_controller.lock().await = None;
                if let Some(cap) = &ctx.kvm_capture {
                    cap.set_controlled(false);
                }
                if let Some(inj) = &ctx.kvm_inject {
                    inj.send(InjectCmd::Leave);
                }
                send_input(ctx, &pid, Message::KvmSeize).await;
                let _ = ctx.evt_tx.send(EngineEvent::KvmStatus {
                    active: false,
                    detail: "已收回控制".to_string(),
                });
            }
        }
        CE::Panic => {
            // Emergency stop (Ctrl+Alt+F12): drop both roles, release everything.
            let src_peer = {
                let mut s = ctx.kvm_source.lock().unwrap();
                let p = if s.remote { s.peer_id.clone() } else { None };
                s.remote = false;
                p
            };
            if let Some(pid) = &src_peer {
                send_input(ctx, pid, Message::KvmLeave).await;
            }
            let controller = ctx.kvm_controller.lock().await.take();
            if let Some(pid) = &controller {
                send_input(ctx, pid, Message::KvmSeize).await;
            }
            if let Some(cap) = &ctx.kvm_capture {
                cap.set_remote(false);
                cap.set_controlled(false);
            }
            if let Some(inj) = &ctx.kvm_inject {
                inj.send(InjectCmd::Leave);
            }
            let _ = ctx.evt_tx.send(EngineEvent::KvmStatus {
                active: false,
                detail: "已紧急释放".to_string(),
            });
            tracing::info!("KVM panic hotkey: released all state");
        }
    }
}

pub(in crate::engine) fn source_peer_if_remote(ctx: &Ctx) -> Option<String> {
    let s = ctx.kvm_source.lock().unwrap();
    if s.remote {
        s.peer_id.clone()
    } else {
        None
    }
}

/// Mark a device trusted and persist it to the config file.
pub(in crate::engine) async fn trust_device(
    ctx: &Ctx,
    id: &str,
    name: &str,
    relationship: Relationship,
) {
    ctx.trusted.lock().await.insert(id.to_string());
    ctx.relationships
        .lock()
        .await
        .insert(id.to_string(), relationship);
    if ctx.config_path.is_some() {
        if let Ok(mut cfg) = Config::load_or_create() {
            if let Some(t) = cfg.trusted.iter_mut().find(|t| t.id == id) {
                t.relationship = relationship;
            } else {
                cfg.trusted.push(TrustEntry {
                    id: id.to_string(),
                    name: name.to_string(),
                    relationship,
                });
            }
            let _ = cfg.save();
        }
    }
    emit_trust_list(ctx).await;
}

/// Change an already-trusted device's relationship (own device <-> contact).
pub(in crate::engine) async fn set_relationship(ctx: &Ctx, id: &str, relationship: Relationship) {
    {
        let mut rels = ctx.relationships.lock().await;
        if !rels.contains_key(id) {
            return; // only re-tag devices we already trust
        }
        rels.insert(id.to_string(), relationship);
    }
    if ctx.config_path.is_some() {
        if let Ok(mut cfg) = Config::load_or_create() {
            if let Some(t) = cfg.trusted.iter_mut().find(|t| t.id == id) {
                t.relationship = relationship;
                let _ = cfg.save();
            }
        }
    }
    emit_trust_list(ctx).await;
}

/// Push the current trusted-device list (with relationships) to the UI.
pub(in crate::engine) async fn emit_trust_list(ctx: &Ctx) {
    let rels = ctx.relationships.lock().await.clone();
    let mut list: Vec<(String, String, Relationship)> = Vec::new();
    if let Ok(cfg) = Config::load_or_create() {
        for t in &cfg.trusted {
            let rel = rels.get(&t.id).copied().unwrap_or(t.relationship);
            list.push((t.id.clone(), t.name.clone(), rel));
        }
    }
    let _ = ctx.evt_tx.send(EngineEvent::TrustList(list));
}

/// Broadcast only to peers tagged as *your own devices* — used for clipboard
/// auto-sync and folder sync, which must never leak to contacts.
pub(in crate::engine) async fn broadcast_self(ctx: &Ctx, msg: Message) -> usize {
    let self_ids: HashSet<String> = {
        let rels = ctx.relationships.lock().await;
        rels.iter()
            .filter(|(_, r)| **r == Relationship::SelfDevice)
            .map(|(id, _)| id.clone())
            .collect()
    };
    let senders: Vec<mpsc::Sender<Message>> = {
        let map = ctx.peers.lock().await;
        map.iter()
            .filter(|(id, _)| self_ids.contains(*id))
            .map(|(_, h)| h.tx.clone())
            .collect()
    };
    let n = senders.len();
    for tx in senders {
        let _ = tx.send(msg.clone()).await;
    }
    n
}

/// Is this peer one of your own devices? (gates folder-sync index on connect)
pub(in crate::engine) async fn is_self_device(ctx: &Ctx, id: &str) -> bool {
    ctx.relationships.lock().await.get(id).copied() == Some(Relationship::SelfDevice)
}

pub(in crate::engine) async fn accept_loop(ctx: Ctx, listener: TcpListener) {
    loop {
        match listener.accept().await {
            Ok((stream, addr)) => {
                tracing::debug!("inbound connection from {addr}");
                let ctx = ctx.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_connection(ctx, stream).await {
                        tracing::debug!("connection closed: {e}");
                    }
                });
            }
            Err(e) => tracing::warn!("accept error: {e}"),
        }
    }
}

pub(in crate::engine) async fn dial_loop(ctx: Ctx, browse_rx: flume::Receiver<ServiceEvent>, self_id: String) {
    while let Ok(event) = browse_rx.recv_async().await {
        let ServiceEvent::ServiceResolved(info) = event else {
            continue;
        };
        let peer_id = info
            .get_property_val_str("id")
            .unwrap_or_default()
            .to_string();
        if peer_id.is_empty() || peer_id == self_id {
            continue;
        }

        let port = info.get_port();
        let addrs: Vec<SocketAddr> = info
            .get_addresses()
            .iter()
            .map(|ip| SocketAddr::new(ip.to_ip_addr(), port))
            .collect();
        if addrs.is_empty() {
            continue;
        }
        // Remember the peer so we can reconnect later without a fresh mDNS event.
        ctx.known_peers.lock().await.insert(peer_id.clone(), addrs.clone());

        // Tie-break: only the lexicographically smaller id dials.
        if self_id >= peer_id || ctx.peers.lock().await.contains_key(&peer_id) {
            continue;
        }
        try_dial(&ctx, &peer_id, &addrs).await;
    }
}

/// Periodically re-dial known peers we connect to but aren't currently linked
/// with — this is what restores the link after a peer restarts.
pub(in crate::engine) async fn reconnect_loop(ctx: Ctx, self_id: String) {
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tick.tick().await;
        let known: Vec<(String, Vec<SocketAddr>)> = ctx
            .known_peers
            .lock()
            .await
            .iter()
            .map(|(id, addrs)| (id.clone(), addrs.clone()))
            .collect();
        for (peer_id, addrs) in known {
            if self_id >= peer_id {
                continue; // the other side is the connector
            }
            if ctx.peers.lock().await.contains_key(&peer_id) {
                continue; // already linked
            }
            try_dial(&ctx, &peer_id, &addrs).await;
        }
    }
}

/// Dial a peer (dedupe against concurrent dials); the peer stays marked until
/// its connection ends so we don't open a second link to it.
pub(in crate::engine) async fn try_dial(ctx: &Ctx, peer_id: &str, addrs: &[SocketAddr]) {
    {
        let mut dialing = ctx.dialing.lock().await;
        if dialing.contains(peer_id) {
            return;
        }
        dialing.insert(peer_id.to_string());
    }
    for addr in addrs {
        if let Ok(stream) = TcpStream::connect(*addr).await {
            tracing::debug!("dialed {peer_id} at {addr}");
            let ctx = ctx.clone();
            let peer_id = peer_id.to_string();
            tokio::spawn(async move {
                if let Err(e) = handle_connection(ctx.clone(), stream).await {
                    tracing::debug!("connection closed: {e}");
                }
                ctx.dialing.lock().await.remove(&peer_id);
            });
            return;
        }
        tracing::debug!("dial {addr} failed");
    }
    ctx.dialing.lock().await.remove(peer_id);
}

pub(in crate::engine) async fn handle_connection(ctx: Ctx, stream: TcpStream) -> Result<()> {
    // Disable Nagle: KVM input is a stream of tiny messages, and Nagle would
    // buffer them for tens of ms waiting to batch — fatal for cursor latency.
    let _ = stream.set_nodelay(true);
    let (mut reader, mut writer) = stream.into_split();

    // Handshake: exchange Hello in both directions.
    write_message(
        &mut writer,
        &ctx.cipher,
        &Message::Hello {
            version: PROTOCOL_VERSION,
            device: ctx.device.clone(),
        },
    )
    .await?;

    let peer = match read_message(&mut reader, &ctx.cipher).await? {
        Message::Hello { version, device } if version == PROTOCOL_VERSION => device,
        Message::Hello { version, .. } => {
            return Err(Error::Protocol(format!(
                "peer protocol version {version} != {PROTOCOL_VERSION}"
            )));
        }
        _ => return Err(Error::Protocol("expected Hello handshake".into())),
    };
    let peer_id = peer.id.to_string();

    // Gate untrusted devices behind a one-time approval prompt (trust-on-first-use).
    if !ctx.trusted.lock().await.contains(&peer_id) {
        let (decision_tx, decision_rx) = oneshot::channel::<Option<Relationship>>();
        ctx.pending_trust.lock().await.insert(peer_id.clone(), decision_tx);
        let _ = ctx.evt_tx.send(EngineEvent::TrustRequest {
            id: peer_id.clone(),
            name: peer.name.clone(),
        });
        tracing::info!("trust requested for '{}' [{}]", peer.name, peer_id);
        let decision = match tokio::time::timeout(Duration::from_secs(180), decision_rx).await {
            Ok(Ok(d)) => d,
            _ => None,
        };
        ctx.pending_trust.lock().await.remove(&peer_id);
        let Some(rel) = decision else {
            tracing::info!("trust denied for '{}' [{}]", peer.name, peer_id);
            return Ok(());
        };
        trust_device(&ctx, &peer_id, &peer.name, rel).await;
    }

    let (out_tx, mut out_rx) = mpsc::channel::<Message>(64);
    let (input_tx, mut input_rx) = mpsc::channel::<Message>(256);
    let reply_tx = out_tx.clone();
    let pending: ResumeMap = Arc::new(Mutex::new(HashMap::new()));
    {
        let mut map = ctx.peers.lock().await;
        if map.contains_key(&peer_id) {
            return Ok(());
        }
        map.insert(
            peer_id.clone(),
            PeerHandle {
                name: peer.name.clone(),
                tx: out_tx,
                input_tx,
                pending_resume: pending.clone(),
            },
        );
    }
    emit_peers(&ctx).await;
    tracing::info!("peer connected: '{}' [{}]", peer.name, peer_id);
    let _ = ctx.evt_tx.send(EngineEvent::Notice(format!("已连接 {}", peer.name)));

    // Writer task drains the outgoing queue to the socket.
    let ctx_writer = ctx.clone();
    let writer_task = tokio::spawn(async move {
        loop {
            // Biased: KVM input is always drained before bulk file/clipboard data.
            let msg = tokio::select! {
                biased;
                m = input_rx.recv() => m,
                m = out_rx.recv() => m,
            };
            let Some(msg) = msg else { break };
            if write_message(&mut writer, &ctx_writer.cipher, &msg)
                .await
                .is_err()
            {
                break;
            }
        }
    });

    // Folder sync: offer our index so the peer can pull files it's missing —
    // but only to your own devices, never to contacts.
    if ctx.sync_dir.is_some() && is_self_device(&ctx, &peer_id).await {
        let ctx2 = ctx.clone();
        let tx = reply_tx.clone();
        tokio::spawn(async move {
            send_sync_index(&ctx2, &tx).await;
        });
    }

    // KVM: advertise capability + screen geometry (only while currently active).
    if ctx.kvm_active.load(Ordering::Relaxed) {
        if let Some(edge) = ctx.kvm_edge {
            let (w, h) = ctx.kvm_screen;
            let _ = reply_tx
                .send(Message::KvmHello {
                    enabled: true,
                    edge,
                    screen_w: w.max(0) as u32,
                    screen_h: h.max(0) as u32,
                })
                .await;
        }
    }

    // Reader loop applies incoming messages until the connection ends.
    let mut transfers: HashMap<u64, Recv> = HashMap::new();
    let outcome = read_loop(&ctx, &mut reader, &peer, &mut transfers, &reply_tx, &pending).await;

    // Cleanup. We intentionally keep `.part` files on disk so the transfer can
    // resume on reconnect.
    ctx.peers.lock().await.remove(&peer_id);
    emit_peers(&ctx).await;
    writer_task.abort();
    // Remote desktop: stop any capture thread + release keys the viewer held.
    if let Some(s) = ctx.screen_stops.lock().await.remove(&peer_id) {
        s.store(true, Ordering::Relaxed);
    }
    ctx.rd_inject.send(InjectCmd::Leave);

    // KVM: if this was the active peer, restore local control and reset the UI
    // (otherwise the status stays stuck on e.g. "控制 anxin" after a drop).
    let mut kvm_was_active = false;
    if ctx.kvm_peer.lock().await.as_ref().map(|k| k.id.as_str()) == Some(peer_id.as_str()) {
        *ctx.kvm_peer.lock().await = None;
        kvm_was_active = true;
    }
    {
        let reset = {
            let mut s = ctx.kvm_source.lock().unwrap();
            if s.remote && s.peer_id.as_deref() == Some(peer_id.as_str()) {
                s.remote = false;
                true
            } else {
                false
            }
        };
        if reset {
            kvm_was_active = true;
            if let Some(cap) = &ctx.kvm_capture {
                cap.set_remote(false);
            }
        }
    }
    if ctx.kvm_controller.lock().await.as_deref() == Some(peer_id.as_str()) {
        kvm_was_active = true;
        *ctx.kvm_controller.lock().await = None;
        if let Some(cap) = &ctx.kvm_capture {
            cap.set_controlled(false);
        }
        if let Some(inj) = &ctx.kvm_inject {
            inj.send(InjectCmd::Leave);
        }
    }
    // Also drop any half-finished cross-screen drag from this peer.
    ctx.pending_drag.lock().await.take();
    if kvm_was_active {
        let _ = ctx.evt_tx.send(EngineEvent::KvmStatus {
            active: false,
            detail: "空闲".to_string(),
        });
    }

    tracing::info!("peer disconnected: '{}' [{}]", peer.name, peer_id);
    let _ = ctx.evt_tx.send(EngineEvent::Notice(format!("已断开 {}", peer.name)));
    outcome
}

/// Spawn background sends of `paths` to all peers, reporting the outcome.
pub(in crate::engine) fn spawn_sends(ctx: &Ctx, paths: Vec<PathBuf>) {
    for path in paths {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let n = send_file_all_peers(&ctx, &path, TransferKind::Download).await;
            if n == 0 {
                let _ = ctx.evt_tx.send(EngineEvent::Notice(format!(
                    "{}：没有已连接的设备",
                    file_name(&path)
                )));
            } else {
                let _ = ctx.evt_tx.send(EngineEvent::FileSent {
                    name: file_name(&path),
                    peers: n,
                });
            }
        });
    }
}

/// Local control channel: another Ferry process (e.g. an Explorer "Send with
/// Ferry" invocation) connects here to hand us file paths to send.
pub(in crate::engine) async fn control_loop(ctx: Ctx, port: u16) {
    let listener = match TcpListener::bind(("127.0.0.1", port)).await {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("control port {port} unavailable: {e}");
            return;
        }
    };
    tracing::info!("control channel on 127.0.0.1:{port}");
    loop {
        let Ok((mut stream, _)) = listener.accept().await else {
            continue;
        };
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let mut buf = String::new();
            if stream.read_to_string(&mut buf).await.is_ok() {
                let mut lines = buf.lines();
                if lines.next() == Some("SEND") {
                    let paths: Vec<PathBuf> = lines
                        .filter(|l| !l.trim().is_empty())
                        .map(PathBuf::from)
                        .collect();
                    if !paths.is_empty() {
                        let _ = ctx
                            .evt_tx
                            .send(EngineEvent::Notice(format!("收到 {} 个待发送文件", paths.len())));
                        spawn_sends(&ctx, paths);
                    }
                }
            }
        });
    }
}

pub(in crate::engine) fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string())
}

/// Record a clipboard item in the bounded history and notify the UI.
pub(in crate::engine) async fn record_history(ctx: &Ctx, content: HistoryContent) {
    let id = ctx.next_id.fetch_add(1, Ordering::Relaxed);
    let (kind, preview) = match &content {
        HistoryContent::Text(t) => ("文本", preview_text(t)),
        HistoryContent::Image { width, height, .. } => ("图片", format!("{width}×{height} 图片")),
    };
    {
        let mut history = ctx.history.lock().await;
        history.insert(0, HistoryItem { id, content });
        let limit = ctx.history_limit;
        history.truncate(limit);
    }
    let _ = ctx.evt_tx.send(EngineEvent::History {
        id,
        kind: kind.to_string(),
        preview,
    });
}

pub(in crate::engine) fn preview_text(text: &str) -> String {
    let trimmed = text.trim();
    let preview: String = trimmed.chars().take(60).collect();
    if trimmed.chars().count() > 60 {
        format!("{preview}…")
    } else {
        preview
    }
}

pub(in crate::engine) fn is_temp_name(rel_path: &str) -> bool {
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    name.starts_with(".ferry-") || name.ends_with(".part")
}

/// Hidden, hash-keyed temp file so partial transfers can resume and never clash.
pub(in crate::engine) fn temp_part_path(dir: &Path, hash: &[u8; 32]) -> PathBuf {
    let prefix: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
    dir.join(format!(".ferry-{prefix}.part"))
}

/// Move a finished `.part` into place, overwriting any existing destination.
pub(in crate::engine) async fn place_file(part: &Path, dest: &Path) -> std::io::Result<()> {
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    if tokio::fs::rename(part, dest).await.is_err() {
        let _ = tokio::fs::remove_file(dest).await;
        tokio::fs::rename(part, dest).await?;
    }
    Ok(())
}

/// Pick a non-clobbering path in `dir` for `name`, adding " (n)" if needed.
pub(in crate::engine) fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let safe = sanitize_filename(name);
    let candidate = dir.join(&safe);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match safe.rsplit_once('.') {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (safe.clone(), String::new()),
    };
    let mut i = 1u32;
    loop {
        let candidate = dir.join(format!("{stem} ({i}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
        i += 1;
    }
}

/// `name.冲突-<from>.ext` filename for a sync conflict copy.
pub(in crate::engine) fn conflict_name(dest: &Path, from: &str) -> String {
    let stem = dest
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let from = sanitize_filename(from);
    match dest.extension().map(|s| s.to_string_lossy().into_owned()) {
        Some(ext) => format!("{stem}.冲突-{from}.{ext}"),
        None => format!("{stem}.冲突-{from}"),
    }
}

/// Reduce a peer-supplied name to a single safe filename component.
pub(in crate::engine) fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    let cleaned: String = base
        .chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "file".to_string()
    } else {
        cleaned
    }
}

/// Safely join a peer-supplied relative path under `base`, rejecting traversal.
pub(in crate::engine) fn safe_join(base: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = base.to_path_buf();
    for comp in rel.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp == ".." || comp.contains('\\') || comp.contains(':') {
            return None;
        }
        out.push(sanitize_filename(comp));
    }
    if out == base {
        None
    } else {
        Some(out)
    }
}

pub(in crate::engine) fn rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    let img = image::RgbaImage::from_raw(width, height, rgba.to_vec())
        .ok_or_else(|| Error::Protocol("invalid image dimensions".into()))?;
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| Error::Protocol(format!("png encode: {e}")))?;
    Ok(out.into_inner())
}

pub(in crate::engine) fn png_to_rgba(png: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|e| Error::Protocol(format!("png decode: {e}")))?
        .to_rgba8();
    Ok((img.width(), img.height(), img.into_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deflate_roundtrips_compressible_and_skips_incompressible() {
        // Compressible (repetitive) data: should compress and round-trip.
        let text = b"ferry ".repeat(4096);
        let (data, compressed) = maybe_deflate(&text);
        assert!(compressed, "repetitive data should compress");
        assert!(data.len() < text.len());
        assert_eq!(inflate(&data).unwrap(), text);

        // Incompressible (pseudo-random) data: should be left raw.
        let mut rnd = vec![0u8; 8192];
        let mut x: u32 = 0x9E3779B9;
        for b in rnd.iter_mut() {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *b = (x >> 24) as u8;
        }
        let (data, compressed) = maybe_deflate(&rnd);
        assert!(!compressed, "random data should not be marked compressed");
        assert_eq!(data, rnd);
    }

    #[test]
    fn png_roundtrip_preserves_pixels() {
        let width = 4;
        let height = 3;
        let rgba: Vec<u8> = (0..width * height * 4).map(|i| (i % 256) as u8).collect();
        let png = rgba_to_png(width, height, &rgba).unwrap();
        let (w, h, back) = png_to_rgba(&png).unwrap();
        assert_eq!((w, h), (width, height));
        assert_eq!(back, rgba);
    }

    #[test]
    fn safe_join_rejects_traversal() {
        let base = Path::new("/sync");
        assert!(safe_join(base, "../etc/passwd").is_none());
        assert!(safe_join(base, "a/../../b").is_none());
        assert!(safe_join(base, "C:\\Windows").is_none());
        assert_eq!(
            safe_join(base, "docs/report.pdf"),
            Some(Path::new("/sync").join("docs").join("report.pdf"))
        );
    }

    #[test]
    fn sanitize_filename_strips_paths_and_illegal_chars() {
        assert_eq!(sanitize_filename("../../evil.sh"), "evil.sh");
        assert_eq!(sanitize_filename("a/b/c.txt"), "c.txt");
        assert_eq!(sanitize_filename("na:me?.txt"), "na_me_.txt");
        assert_eq!(sanitize_filename(""), "file");
    }

    #[test]
    fn is_temp_name_detects_partials() {
        assert!(is_temp_name(".ferry-0011aabb.part"));
        assert!(is_temp_name("sub/dir/.ferry-deadbeef.part"));
        assert!(!is_temp_name("docs/report.pdf"));
    }

    #[test]
    fn conflict_name_inserts_marker() {
        assert_eq!(conflict_name(Path::new("/s/a.txt"), "PC-1"), "a.冲突-PC-1.txt");
        assert_eq!(conflict_name(Path::new("/s/notes"), "PC/2"), "notes.冲突-2");
    }
}
