#![windows_subsystem = "windows"]

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui;
use egui::{Color32, CornerRadius, FontId, Margin, RichText, Stroke};
use ferry_core::{start, Config, EngineEvent, EngineHandle, KvmEdge, Relationship, RemoteInput};

mod ai;
mod terminal;

// --- palette (light, commercial) -------------------------------------------
const APP_BG: Color32 = Color32::from_rgb(246, 247, 249);
const SIDEBAR_BG: Color32 = Color32::from_rgb(255, 255, 255);
const CARD: Color32 = Color32::from_rgb(255, 255, 255);
const BORDER: Color32 = Color32::from_rgb(229, 231, 235);
const INK: Color32 = Color32::from_rgb(31, 37, 51);
const MUTED: Color32 = Color32::from_rgb(107, 114, 128);
const ACCENT: Color32 = Color32::from_rgb(79, 70, 229);
const ACCENT_SOFT: Color32 = Color32::from_rgb(238, 238, 252);
const GOOD: Color32 = Color32::from_rgb(22, 163, 74);
const GOOD_SOFT: Color32 = Color32::from_rgb(231, 246, 236);
const CHIP_BG: Color32 = Color32::from_rgb(243, 244, 246);

fn main() -> eframe::Result {
    let _guard = ferry_core::init_logging();

    let restarted = std::env::args().any(|a| a == "--restarted");
    let send_paths = parse_send_args();
    let config = Config::load_or_create().unwrap_or_default();
    let ctrl_port = config.port.wrapping_add(1);

    // Single instance: if Ferry is already running, hand off any files and exit.
    // Skip when we just relaunched ourselves — the old instance is still shutting
    // down and would otherwise answer the probe and make us exit immediately
    // (the "保存并重启 didn't restart" bug).
    if !restarted && try_forward(ctrl_port, &send_paths) {
        return Ok(());
    }
    // After a self-restart, wait for the previous instance to release the port
    // before the engine tries to bind it.
    if restarted {
        wait_for_port_free(config.port, std::time::Duration::from_secs(4));
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1040.0, 720.0])
            .with_min_inner_size([760.0, 560.0])
            .with_icon(make_app_icon())
            .with_title("Ferry — 局域网共享"),
        ..Default::default()
    };
    eframe::run_native(
        "Ferry",
        options,
        Box::new(move |cc| Ok(Box::new(FerryApp::new(cc, send_paths)))),
    )
}

/// Collect paths after a `--send` flag (used by the Explorer context menu).
fn parse_send_args() -> Vec<PathBuf> {
    let mut args = std::env::args().skip(1);
    let mut paths = Vec::new();
    while let Some(a) = args.next() {
        if a == "--send" {
            for p in args.by_ref() {
                paths.push(PathBuf::from(p));
            }
        }
    }
    paths
}

/// Returns true if a running Ferry was reached (and given the files) — caller exits.
fn try_forward(port: u16, paths: &[PathBuf]) -> bool {
    use std::io::Write;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    match std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(400)) {
        Ok(mut stream) => {
            if !paths.is_empty() {
                let mut payload = String::from("SEND\n");
                for p in paths {
                    payload.push_str(&p.display().to_string());
                    payload.push('\n');
                }
                let _ = stream.write_all(payload.as_bytes());
                let _ = stream.flush();
            }
            true
        }
        Err(_) => false,
    }
}

/// Block (up to `timeout`) until `port` can be bound — i.e. the previous
/// instance has fully exited and released it.
fn wait_for_port_free(port: u16, timeout: std::time::Duration) {
    let addr = std::net::SocketAddr::from(([0, 0, 0, 0], port));
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        match std::net::TcpListener::bind(addr) {
            Ok(l) => {
                drop(l);
                return;
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(80)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Devices,
    Files,
    History,
    Sync,
    RemoteDesktop,
    Kvm,
    Terminal,
    Settings,
}

/// State updated by the engine-event bridge thread and read by the UI.
#[derive(Default)]
struct Shared {
    peers: Vec<String>,
    log: VecDeque<String>,
    /// transfer id -> (label, done, total).
    transfers: BTreeMap<u64, (String, u64, u64)>,
    /// clipboard history, newest first: (id, kind, preview).
    history: Vec<(u64, String, String)>,
    /// recently received files, newest first: (name, path).
    received: Vec<(String, PathBuf)>,
    /// queued device trust prompts: (device id, name).
    pending_trust: VecDeque<(String, String)>,
    /// KVM status line + whether input is currently bridging.
    kvm_status: String,
    kvm_active: bool,
    /// Peer screen geometry from `KvmHello` (for the KVM layout editor).
    kvm_peer_screen: Option<(u32, u32)>,
    kvm_peer_name: String,
    /// A layout (edge) mirrored from the peer, to apply to our editor.
    kvm_layout_in: Option<KvmEdge>,
    /// Composited remote-desktop framebuffer (w, h, rgba) + dirty flag, and the
    /// number of monitors the host reported (for the picker).
    screen_buf: Option<(u32, u32, Vec<u8>)>,
    screen_dirty: bool,
    screen_monitors: u32,
    /// Trusted devices and how they're tagged: (id, name, relationship).
    trust_list: Vec<(String, String, Relationship)>,
}

impl Shared {
    fn apply(&mut self, ev: EngineEvent) {
        match ev {
            EngineEvent::Peers(p) => self.peers = p,
            EngineEvent::FileReceived { name, from, path } => {
                self.received.insert(0, (name.clone(), path));
                self.received.truncate(50);
                self.push_log(format!("收到 {name} ← {from}"));
            }
            EngineEvent::FileSent { name, peers } => self.push_log(format!("已发送 {name} → {peers} 台")),
            EngineEvent::Progress { id, label, done, total } => {
                self.transfers.insert(id, (label, done, total));
            }
            EngineEvent::TrustRequest { id, name } => {
                if !self.pending_trust.iter().any(|(pid, _)| pid == &id) {
                    self.pending_trust.push_back((id, name));
                }
            }
            EngineEvent::TrustList(list) => self.trust_list = list,
            EngineEvent::History { id, kind, preview } => {
                self.history.insert(0, (id, kind, preview));
                self.history.truncate(100);
            }
            EngineEvent::KvmStatus { active, detail } => {
                self.kvm_active = active;
                self.kvm_status = detail;
            }
            EngineEvent::KvmPeerGeom { name, w, h } => {
                self.kvm_peer_name = name;
                self.kvm_peer_screen = Some((w, h));
            }
            EngineEvent::KvmLayout { edge } => {
                self.kvm_layout_in = Some(edge);
            }
            EngineEvent::ScreenInfo { monitors } => {
                self.screen_monitors = monitors;
            }
            EngineEvent::ScreenBegin { w, h } => {
                self.screen_buf = Some((w, h, vec![0u8; (w as usize) * (h as usize) * 4]));
                self.screen_dirty = true;
            }
            EngineEvent::ScreenTile { x, y, w, h, rgba } => {
                if let Some((bw, bh, buf)) = &mut self.screen_buf {
                    let (bw, bh) = (*bw, *bh);
                    let copy_w = (w.min(bw.saturating_sub(x)) as usize) * 4;
                    for row in 0..h {
                        let dy = y + row;
                        if dy >= bh {
                            break;
                        }
                        let drow = ((dy * bw + x) * 4) as usize;
                        let srow = (row * w * 4) as usize;
                        if drow + copy_w <= buf.len() && srow + copy_w <= rgba.len() {
                            buf[drow..drow + copy_w].copy_from_slice(&rgba[srow..srow + copy_w]);
                        }
                    }
                    self.screen_dirty = true;
                }
            }
            EngineEvent::Notice(m) => self.push_log(m),
            EngineEvent::Error(m) => self.push_log(format!("⚠ {m}")),
        }
    }

    fn push_log(&mut self, line: String) {
        self.log.push_front(line);
        self.log.truncate(200);
    }
}

struct FerryApp {
    handle: EngineHandle,
    shared: Arc<Mutex<Shared>>,
    device_name: String,
    page: Page,
    name_edit: String,
    room_edit: String,
    port_edit: String,
    download_edit: String,
    sync_edit: String,
    kvm_enabled_edit: bool,
    kvm_edge_edit: Option<KvmEdge>,
    /// This machine's real screen size (px), for proportional layout boxes.
    local_screen: (u32, u32),
    /// Normalized (0..1) centers of the two draggable screen boxes.
    kvm_local_n: egui::Vec2,
    kvm_peer_n: egui::Vec2,
    /// Last edge we broadcast to the peer (suppresses re-send + echo loops).
    kvm_edge_sent: Option<KvmEdge>,
    /// SSH terminal tab state.
    terminal: terminal::TerminalManager,
    /// Remote desktop: peer whose screen we're viewing (None = not viewing).
    screen_viewing: Option<String>,
    /// Cached frame texture.
    screen_tex: Option<egui::TextureHandle>,
    /// Last normalized cursor position sent (dedupe) + last modifier state sent.
    screen_last_mouse: Option<(u16, u16)>,
    screen_mods: egui::Modifiers,
    /// Stream settings the viewer requests.
    rd_monitor: u32,
    rd_fps: u8,
    rd_quality: u8,
    rd_max_w: u32,
    /// Request H.264 video (vs JPEG tiles). Host falls back to tiles if it can't encode.
    rd_h264: bool,
}

/// Map an egui logical key to a Windows virtual-key code (for remote control).
fn egui_key_to_vk(k: egui::Key) -> Option<u16> {
    use egui::Key::*;
    let vk: u16 = match k {
        ArrowDown => 0x28,
        ArrowLeft => 0x25,
        ArrowRight => 0x27,
        ArrowUp => 0x26,
        Escape => 0x1B,
        Tab => 0x09,
        Backspace => 0x08,
        Enter => 0x0D,
        Space => 0x20,
        Insert => 0x2D,
        Delete => 0x2E,
        Home => 0x24,
        End => 0x23,
        PageUp => 0x21,
        PageDown => 0x22,
        Num0 => 0x30,
        Num1 => 0x31,
        Num2 => 0x32,
        Num3 => 0x33,
        Num4 => 0x34,
        Num5 => 0x35,
        Num6 => 0x36,
        Num7 => 0x37,
        Num8 => 0x38,
        Num9 => 0x39,
        A => 0x41,
        B => 0x42,
        C => 0x43,
        D => 0x44,
        E => 0x45,
        F => 0x46,
        G => 0x47,
        H => 0x48,
        I => 0x49,
        J => 0x4A,
        K => 0x4B,
        L => 0x4C,
        M => 0x4D,
        N => 0x4E,
        O => 0x4F,
        P => 0x50,
        Q => 0x51,
        R => 0x52,
        S => 0x53,
        T => 0x54,
        U => 0x55,
        V => 0x56,
        W => 0x57,
        X => 0x58,
        Y => 0x59,
        Z => 0x5A,
        F1 => 0x70,
        F2 => 0x71,
        F3 => 0x72,
        F4 => 0x73,
        F5 => 0x74,
        F6 => 0x75,
        F7 => 0x76,
        F8 => 0x77,
        F9 => 0x78,
        F10 => 0x79,
        F11 => 0x7A,
        F12 => 0x7B,
        _ => return None,
    };
    Some(vk)
}

impl FerryApp {
    fn new(cc: &eframe::CreationContext<'_>, send_paths: Vec<PathBuf>) -> Self {
        install_cjk_font(&cc.egui_ctx);
        install_theme(&cc.egui_ctx);

        let config = Config::load_or_create().unwrap_or_default();
        let device_name = config.device_name.clone();
        let name_edit = config.device_name.clone();
        let room_edit = config.room.clone();
        let port_edit = config.port.to_string();
        let download_edit = config.download_dir.display().to_string();
        let sync_edit = config
            .sync_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let kvm_enabled_edit = config.kvm_enabled;
        let kvm_edge_edit = config.kvm_edge;
        let local_screen = {
            let (w, h) = ferry_core::kvm::screen_size();
            (w.max(1) as u32, h.max(1) as u32)
        };
        let (kvm_local_n, kvm_peer_n) = default_layout(kvm_edge_edit);

        let (handle, events) = start(config);
        if !send_paths.is_empty() {
            handle.send_files(send_paths);
        }

        let shared = Arc::new(Mutex::new(Shared::default()));
        {
            let shared = shared.clone();
            let ctx = cc.egui_ctx.clone();
            std::thread::Builder::new()
                .name("ferry-gui-bridge".into())
                .spawn(move || {
                    while let Some(ev) = events.recv() {
                        shared.lock().unwrap().apply(ev);
                        ctx.request_repaint();
                    }
                })
                .expect("spawn bridge thread");
        }

        Self {
            handle,
            shared,
            device_name,
            page: Page::Devices,
            name_edit,
            room_edit,
            port_edit,
            download_edit,
            sync_edit,
            kvm_enabled_edit,
            kvm_edge_edit,
            local_screen,
            kvm_local_n,
            kvm_peer_n,
            kvm_edge_sent: kvm_edge_edit,
            terminal: terminal::TerminalManager::default(),
            screen_viewing: None,
            screen_tex: None,
            screen_last_mouse: None,
            screen_mods: egui::Modifiers::default(),
            rd_monitor: 0,
            rd_fps: 10,
            rd_quality: 70,
            rd_max_w: 1280,
            rd_h264: true,
        }
    }

    fn save_and_restart(&self) {
        match Config::load_or_create() {
            Ok(mut c) => {
                c.device_name = self.name_edit.trim().to_string();
                c.room = self.room_edit.trim().to_string();
                if let Ok(p) = self.port_edit.trim().parse::<u16>() {
                    c.port = p;
                }
                if !self.download_edit.trim().is_empty() {
                    c.download_dir = PathBuf::from(self.download_edit.trim());
                }
                let s = self.sync_edit.trim();
                c.sync_dir = if s.is_empty() { None } else { Some(PathBuf::from(s)) };
                c.kvm_enabled = self.kvm_enabled_edit;
                c.kvm_edge = self.kvm_edge_edit;
                if let Err(e) = c.save() {
                    tracing::warn!("save config: {e}");
                }
            }
            Err(e) => tracing::warn!("load config: {e}"),
        }
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe).arg("--restarted").spawn();
        }
        std::process::exit(0);
    }

    fn trust_modal(&mut self, ctx: &egui::Context) {
        let pending = self.shared.lock().unwrap().pending_trust.front().cloned();
        let Some((id, name)) = pending else {
            return;
        };
        egui::Window::new("新设备请求连接")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.label(RichText::new(format!("设备「{name}」想要连接。")).size(15.0));
                let short: String = id.chars().take(8).collect();
                ui.label(RichText::new(format!("ID: {short}")).size(11.0).color(MUTED));
                ui.add_space(8.0);
                ui.label(
                    RichText::new("这是你自己的设备，还是同事的？")
                        .size(12.0)
                        .color(MUTED),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if primary_button(ui, "🖥 我的设备")
                        .on_hover_text("剪贴板与文件夹会自动双向同步")
                        .clicked()
                    {
                        self.handle.set_trust(id.clone(), name.clone(), Some(Relationship::SelfDevice));
                        self.shared.lock().unwrap().pending_trust.pop_front();
                    }
                    if ui
                        .button("👤 同事")
                        .on_hover_text("只在你主动发送时收发，绝不自动同步剪贴板/文件夹")
                        .clicked()
                    {
                        self.handle.set_trust(id.clone(), name.clone(), Some(Relationship::Contact));
                        self.shared.lock().unwrap().pending_trust.pop_front();
                    }
                    if ui.button("拒绝").clicked() {
                        self.handle.set_trust(id.clone(), name.clone(), None);
                        self.shared.lock().unwrap().pending_trust.pop_front();
                    }
                });
                ui.add_space(2.0);
            });
    }

    fn nav(&mut self, ui: &mut egui::Ui, page: Page, label: &str) {
        if nav_item(ui, self.page == page, label) {
            self.page = page;
        }
        ui.add_space(2.0);
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, peer_count: usize) {
        ui.add_space(6.0);
        ui.label(RichText::new("Ferry").size(22.0).strong().color(ACCENT));
        ui.label(RichText::new("局域网共享").size(11.5).color(MUTED));
        ui.add_space(16.0);

        // Grouped nav: the connection hub, then 共享 / 远程 / 工具 sections.
        self.nav(ui, Page::Devices, "🖥   设备");
        nav_header(ui, "共享");
        self.nav(ui, Page::Files, "📤   发送文件");
        self.nav(ui, Page::History, "📋   剪贴板");
        self.nav(ui, Page::Sync, "🔄   文件夹同步");
        nav_header(ui, "远程");
        self.nav(ui, Page::RemoteDesktop, "🖵   远程桌面");
        self.nav(ui, Page::Kvm, "🖱   键鼠共享");
        nav_header(ui, "工具");
        self.nav(ui, Page::Terminal, "💻   SSH 终端");
        self.nav(ui, Page::Settings, "⚙   设置");

        ui.add_space(16.0);
        if peer_count > 0 {
            badge(ui, &format!("● 已连接 {peer_count} 台"), GOOD, GOOD_SOFT);
        } else {
            badge(ui, "○ 未连接", MUTED, CHIP_BG);
        }
        ui.add_space(6.0);
        ui.label(RichText::new(format!("本机：{}", self.device_name)).size(11.0).color(MUTED));

        if self.kvm_enabled_edit {
            let (detail, active) = {
                let s = self.shared.lock().unwrap();
                (s.kvm_status.clone(), s.kvm_active)
            };
            ui.add_space(6.0);
            let text = if detail.is_empty() {
                "KVM 就绪".to_string()
            } else {
                format!("KVM：{detail}")
            };
            let (fg, bg) = if active { (ACCENT, ACCENT_SOFT) } else { (GOOD, GOOD_SOFT) };
            badge(ui, &text, fg, bg);
        }
    }

    fn log_bar(&self, ui: &mut egui::Ui) {
        ui.add_space(2.0);
        ui.label(RichText::new("活动日志").size(12.5).strong().color(MUTED));
        ui.add_space(4.0);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let s = self.shared.lock().unwrap();
                if s.log.is_empty() {
                    ui.label(RichText::new("（暂无活动）").size(12.0).color(MUTED));
                }
                for line in &s.log {
                    ui.label(RichText::new(line).size(12.5).color(INK));
                }
            });
    }

    fn content(&mut self, ui: &mut egui::Ui) {
        // The terminal owns its full-area dark canvas (no title/card/scroll).
        if self.page == Page::Terminal {
            self.terminal.ui(ui);
            return;
        }
        let title = match self.page {
            Page::Devices => "设备",
            Page::Files => "发送文件",
            Page::History => "剪贴板",
            Page::Sync => "文件夹同步",
            Page::RemoteDesktop => "远程桌面",
            Page::Kvm => "键鼠共享 (KVM)",
            Page::Terminal => "SSH 终端",
            Page::Settings => "设置",
        };
        ui.label(RichText::new(title).size(20.0).strong().color(INK));
        ui.add_space(12.0);

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| match self.page {
                Page::Devices => card(ui, |ui| self.devices_body(ui)),
                Page::Files => card(ui, |ui| self.files_body(ui)),
                Page::History => card(ui, |ui| self.history_body(ui)),
                Page::Sync => card(ui, |ui| self.sync_body(ui)),
                Page::RemoteDesktop => card(ui, |ui| self.remote_desktop_body(ui)),
                Page::Kvm => card(ui, |ui| self.kvm_body(ui)),
                Page::Terminal => {}
                Page::Settings => card(ui, |ui| self.settings_body(ui)),
            });
    }

    fn devices_body(&mut self, ui: &mut egui::Ui) {
        // Pairing code up front — editable right here; it's the key to connecting.
        let mut save_room = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new("配对码").size(13.0).strong().color(INK));
            ui.add(
                egui::TextEdit::singleline(&mut self.room_edit)
                    .desired_width(170.0)
                    .font(egui::TextStyle::Monospace)
                    .hint_text("配对码"),
            );
            if ui.small_button("📋 复制").clicked() {
                ui.ctx().copy_text(self.room_edit.trim().to_string());
            }
            if ui
                .button("💾 保存")
                .on_hover_text("更改配对码会保存并重启 Ferry 以生效")
                .clicked()
            {
                save_room = true;
            }
        });
        ui.label(
            RichText::new("同一配对码 + 同网段的设备会自动发现并连接。改完点「保存」会重启生效。")
                .size(11.5)
                .color(MUTED),
        );
        if save_room {
            self.save_and_restart();
        }
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(8.0);

        let (peers, trust_list) = {
            let s = self.shared.lock().unwrap();
            (s.peers.clone(), s.trust_list.clone())
        };

        ui.label(RichText::new("在线").size(12.0).strong().color(INK));
        ui.add_space(2.0);
        if peers.is_empty() {
            ui.label(
                RichText::new("还没有设备连接进来。确保同网段、配对码一致并放行防火墙；新设备首次连接需在弹窗里确认信任。")
                    .size(12.0)
                    .color(MUTED),
            );
        } else {
            for p in &peers {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("●").color(GOOD));
                    ui.label(RichText::new(p).size(14.0).color(INK));
                });
            }
        }

        // Trusted devices + relationship management. "My devices" auto-sync
        // clipboard/folders to each other; "contacts" only get explicit sends.
        if !trust_list.is_empty() {
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(6.0);
            ui.label(RichText::new("已信任的设备").size(12.0).strong().color(INK));
            ui.label(
                RichText::new("「我的设备」之间自动双向同步剪贴板/文件夹；「同事」只在你主动发送时收发。")
                    .size(11.0)
                    .color(MUTED),
            );
            ui.add_space(4.0);
            for (id, name, rel) in &trust_list {
                let online = peers.contains(name);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(if online { "●" } else { "○" })
                            .color(if online { GOOD } else { MUTED }),
                    );
                    ui.label(RichText::new(name).size(13.5).color(INK));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let is_self = *rel == Relationship::SelfDevice;
                        if ui.selectable_label(!is_self, "👤 同事").clicked() && is_self {
                            self.handle.set_relationship(id.clone(), Relationship::Contact);
                        }
                        if ui.selectable_label(is_self, "🖥 我的设备").clicked() && !is_self {
                            self.handle
                                .set_relationship(id.clone(), Relationship::SelfDevice);
                        }
                    });
                });
            }
        }
    }

    fn files_body(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if primary_button(ui, "📤  发送文件…").clicked() {
                if let Some(paths) = rfd::FileDialog::new()
                    .set_title("选择要发送的文件")
                    .pick_files()
                {
                    self.handle.send_files(paths);
                }
            }
            if ui.button("📂  打开接收目录").clicked() {
                let _ = open::that(&self.download_edit);
            }
            if ui.button("🧹  清除已完成").clicked() {
                self.shared
                    .lock()
                    .unwrap()
                    .transfers
                    .retain(|_, (_, done, total)| done < total);
            }
        });
        ui.add_space(10.0);

        let transfers: Vec<(u64, String, u64, u64)> = {
            let s = self.shared.lock().unwrap();
            s.transfers
                .iter()
                .map(|(id, (label, done, total))| (*id, label.clone(), *done, *total))
                .collect()
        };
        if transfers.is_empty() {
            ui.label(RichText::new("暂无传输").size(12.5).color(MUTED));
        } else {
            for (id, label, done, total) in transfers {
                ui.horizontal(|ui| {
                    let frac = if total > 0 {
                        (done as f32 / total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .desired_width(320.0)
                            .text(RichText::new(format!("{label}  {}", human(done, total))).size(12.0)),
                    );
                    if done < total && ui.button("取消").clicked() {
                        self.handle.cancel_transfer(id);
                    }
                });
            }
        }

        let received: Vec<(String, PathBuf)> = self.shared.lock().unwrap().received.clone();
        if !received.is_empty() {
            ui.add_space(12.0);
            ui.label(RichText::new("最近接收").size(13.0).strong().color(MUTED));
            ui.add_space(4.0);
            for (name, path) in received.iter().take(12) {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(name).size(13.0));
                    if ui.small_button("在文件夹中显示").clicked() {
                        reveal(path);
                    }
                });
            }
        }
    }

    fn history_body(&self, ui: &mut egui::Ui) {
        let history: Vec<(u64, String, String)> = self.shared.lock().unwrap().history.clone();
        if history.is_empty() {
            ui.label(RichText::new("还没有共享过剪贴板内容").color(MUTED));
            return;
        }
        for (id, kind, preview) in history {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("[{kind}]")).size(12.0).color(ACCENT));
                ui.label(RichText::new(&preview).size(13.0).color(INK));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("复制").clicked() {
                        self.handle.copy_history(id);
                    }
                });
            });
            ui.separator();
        }
    }

    fn sync_body(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.sync_edit)
                    .hint_text("未开启")
                    .desired_width(330.0),
            );
            if ui.button("选择…").clicked() {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_title("选择同步文件夹")
                    .pick_folder()
                {
                    self.sync_edit = dir.display().to_string();
                }
            }
            if ui.button("清空").clicked() {
                self.sync_edit.clear();
            }
        });
        ui.add_space(8.0);
        ui.label(
            RichText::new("新增 / 修改 / 删除会同步给同伴；删除走对方回收站,冲突另存为 .冲突- 副本。")
                .size(12.5)
                .color(MUTED),
        );
        ui.label(
            RichText::new("排除规则在 config.toml 的 sync_excludes 配置。修改后到「设置」点保存并重启。")
                .size(12.5)
                .color(MUTED),
        );
    }

    /// Remote desktop (screen sharing + control): pick a peer, stream + control.
    /// Codec the viewer requests: 1 = H.264, 0 = JPEG tiles.
    fn rd_codec(&self) -> u8 {
        if self.rd_h264 { 1 } else { 0 }
    }

    fn remote_desktop_body(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("远程桌面（屏幕共享 + 控制）").size(14.0).strong().color(INK));
        ui.label(
            RichText::new("实时查看并控制另一台设备（对端需运行 Ferry 并已配对）。")
                .size(12.0)
                .color(MUTED),
        );
        ui.add_space(6.0);
        // Quick presets: 低/中/高 set fps + quality + clarity together. Highlight the
        // one matching the current settings; re-apply live if already viewing.
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("预设").size(12.0).color(MUTED));
            let cur = (self.rd_fps, self.rd_quality, self.rd_max_w);
            let presets: [(&str, (u8, u8, u32), &str); 3] = [
                ("低", (5, 40, 1280), "省资源 / 弱网：5 fps · 画质 40 · 1280px"),
                ("中", (15, 75, 1920), "均衡：15 fps · 画质 75 · 1920px"),
                ("高", (30, 90, 2560), "高清：30 fps · 画质 90 · 2560px"),
            ];
            let mut chosen: Option<(u8, u8, u32)> = None;
            for (lbl, vals, hint) in presets {
                if ui.selectable_label(cur == vals, lbl).on_hover_text(hint).clicked() {
                    chosen = Some(vals);
                }
            }
            if let Some((f, q, w)) = chosen {
                self.rd_fps = f;
                self.rd_quality = q;
                self.rd_max_w = w;
                // Apply immediately to the running stream, if any.
                if let Some(who) = self.screen_viewing.clone() {
                    self.handle.view_screen(
                        who,
                        true,
                        self.rd_monitor,
                        self.rd_fps,
                        self.rd_max_w,
                        self.rd_quality,
                        self.rd_codec(),
                    );
                }
            }
        });
        // Fine-grained stream settings — applied live if a stream is running.
        let before = (self.rd_fps, self.rd_quality, self.rd_max_w, self.rd_h264);
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.rd_h264, "H.264")
                .on_hover_text("用 H.264 视频编码：动态画面更省带宽（对端不支持会自动回退到 JPEG 分块）");
            ui.separator();
            ui.label(RichText::new("帧率").size(12.0).color(MUTED));
            egui::ComboBox::from_id_salt("rd_fps")
                .selected_text(format!("{} fps", self.rd_fps))
                .show_ui(ui, |ui| {
                    for f in [5u8, 10, 15, 20, 30] {
                        ui.selectable_value(&mut self.rd_fps, f, format!("{f} fps"));
                    }
                });
            ui.label(RichText::new("画质").size(12.0).color(MUTED));
            egui::ComboBox::from_id_salt("rd_q")
                .selected_text(self.rd_quality.to_string())
                .show_ui(ui, |ui| {
                    for q in [40u8, 60, 75, 90] {
                        ui.selectable_value(&mut self.rd_quality, q, q.to_string());
                    }
                });
            ui.label(RichText::new("清晰度").size(12.0).color(MUTED));
            egui::ComboBox::from_id_salt("rd_w")
                .selected_text(format!("{}px", self.rd_max_w))
                .show_ui(ui, |ui| {
                    for w in [800u32, 1280, 1920, 2560] {
                        ui.selectable_value(&mut self.rd_max_w, w, format!("{w}px"));
                    }
                });
        });
        // If a setting changed while viewing, re-apply to the running stream
        // (a codec change re-requests the stream in the new format).
        if (self.rd_fps, self.rd_quality, self.rd_max_w, self.rd_h264) != before {
            if let Some(who) = self.screen_viewing.clone() {
                self.handle.view_screen(
                    who,
                    true,
                    self.rd_monitor,
                    self.rd_fps,
                    self.rd_max_w,
                    self.rd_quality,
                    self.rd_codec(),
                );
            }
        }
        ui.add_space(4.0);
        let peers = { self.shared.lock().unwrap().peers.clone() };
        let mons = self.shared.lock().unwrap().screen_monitors;
        ui.horizontal_wrapped(|ui| {
            if let Some(who) = self.screen_viewing.clone() {
                ui.label(RichText::new(format!("正在查看：{who}")).color(ACCENT));
                if ui.button("⏹ 停止").clicked() {
                    self.handle.view_screen(who.clone(), false, 0, 0, 0, 0, 0);
                    self.screen_viewing = None;
                    self.screen_tex = None;
                    let mut s = self.shared.lock().unwrap();
                    s.screen_buf = None;
                    s.screen_dirty = false;
                }
                if mons > 1 {
                    ui.separator();
                    ui.label(RichText::new("显示器").size(12.0).color(MUTED));
                    for i in 0..mons {
                        if ui
                            .selectable_label(self.rd_monitor == i, format!("{}", i + 1))
                            .clicked()
                        {
                            self.rd_monitor = i;
                            self.handle.view_screen(
                                who.clone(),
                                true,
                                self.rd_monitor,
                                self.rd_fps,
                                self.rd_max_w,
                                self.rd_quality,
                                self.rd_codec(),
                            );
                        }
                    }
                }
            } else if peers.is_empty() {
                ui.label(RichText::new("（无已连接设备）").color(MUTED));
            } else {
                for p in &peers {
                    if ui.button(format!("▶ 查看 {p}")).clicked() {
                        self.rd_monitor = 0;
                        self.handle.view_screen(
                            p.clone(),
                            true,
                            0,
                            self.rd_fps,
                            self.rd_max_w,
                            self.rd_quality,
                            self.rd_codec(),
                        );
                        self.screen_viewing = Some(p.clone());
                    }
                }
            }
        });
        if self.screen_viewing.is_some() {
            // Rebuild the texture from the composited buffer when it changed.
            let frame = {
                let mut s = self.shared.lock().unwrap();
                if s.screen_dirty {
                    s.screen_dirty = false;
                    s.screen_buf.clone()
                } else {
                    None
                }
            };
            if let Some((w, h, buf)) = frame {
                if w > 0 && h > 0 && (w as usize) * (h as usize) * 4 == buf.len() {
                    let img =
                        egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &buf);
                    self.screen_tex = Some(ui.ctx().load_texture(
                        "remote_screen",
                        img,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
            ui.add_space(6.0);
            let peer = self.screen_viewing.clone();
            if let (Some(tex), Some(peer)) = (self.screen_tex.as_ref().cloned(), peer) {
                // Fill the available width; bound the height by the real window
                // height (we're inside a ScrollArea, so available_height is unbounded).
                // egui keeps the image's aspect ratio within these maxima.
                let avail_w = ui.available_width();
                let top = ui.min_rect().bottom();
                let view_h = ui.ctx().content_rect().height();
                let avail_h = (view_h - top - 44.0).max(240.0); // leave room for the hint line
                let resp = ui.add(
                    egui::Image::new(&tex)
                        .max_width(avail_w)
                        .max_height(avail_h)
                        .sense(egui::Sense::click_and_drag()),
                );
                let rect = resp.rect;
                if resp.clicked() || resp.dragged() {
                    resp.request_focus();
                }
                let focused = resp.has_focus();
                let hovering = resp.hovered();
                let mut inputs: Vec<RemoteInput> = Vec::new();
                // Absolute cursor (normalized), sent only when it moved.
                if let Some(p) = resp.hover_pos() {
                    if rect.width() > 1.0 && rect.height() > 1.0 {
                        let nx = (((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0) * 65535.0)
                            as u16;
                        let ny = (((p.y - rect.top()) / rect.height()).clamp(0.0, 1.0) * 65535.0)
                            as u16;
                        if self.screen_last_mouse != Some((nx, ny)) {
                            self.screen_last_mouse = Some((nx, ny));
                            inputs.push(RemoteInput::MouseMove { x_norm: nx, y_norm: ny });
                        }
                    }
                }
                ui.input(|i| {
                    for (btn, code) in [
                        (egui::PointerButton::Primary, 0u8),
                        (egui::PointerButton::Secondary, 1),
                        (egui::PointerButton::Middle, 2),
                    ] {
                        if hovering && i.pointer.button_pressed(btn) {
                            inputs.push(RemoteInput::MouseButton { button: code, down: true });
                        }
                        if i.pointer.button_released(btn) {
                            inputs.push(RemoteInput::MouseButton { button: code, down: false });
                        }
                    }
                    if hovering {
                        let d = i.smooth_scroll_delta;
                        let dy = (d.y / 40.0).round() as i16;
                        let dx = (d.x / 40.0).round() as i16;
                        if dx != 0 || dy != 0 {
                            inputs.push(RemoteInput::Wheel { dx, dy });
                        }
                    }
                    if focused {
                        for ev in &i.events {
                            match ev {
                                // Printable text (handles punctuation, IME, non-ASCII).
                                egui::Event::Text(t) => {
                                    inputs.push(RemoteInput::Text { text: t.clone() });
                                }
                                egui::Event::Key { key, pressed, modifiers, .. } => {
                                    if let Some(vk) = egui_key_to_vk(*key) {
                                        // Letters/digits/space come via Text unless a
                                        // shortcut modifier (Ctrl/Alt) is held; control
                                        // keys (arrows, F-keys, Enter, …) always use VK.
                                        let textual = vk == 0x20 || (0x30..=0x5A).contains(&vk);
                                        if !(textual && !modifiers.ctrl && !modifiers.alt) {
                                            inputs.push(RemoteInput::Key { vk, down: *pressed });
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                });
                // Modifier (Ctrl/Shift/Alt) down/up deltas, for shortcuts.
                if focused {
                    let m = ui.input(|i| i.modifiers);
                    for (now, was, vk) in [
                        (m.ctrl, self.screen_mods.ctrl, 0x11u16),
                        (m.shift, self.screen_mods.shift, 0x10),
                        (m.alt, self.screen_mods.alt, 0x12),
                    ] {
                        if now != was {
                            inputs.push(RemoteInput::Key { vk, down: now });
                        }
                    }
                    self.screen_mods = m;
                }
                for inp in inputs {
                    self.handle.remote_input(peer.clone(), inp);
                }
                ui.label(
                    RichText::new("点击画面获取键盘焦点 · 鼠标移动/点击/拖拽/滚轮 + 完整键盘（含标点/中文输入法）+ Ctrl/Shift/Alt 快捷键")
                        .size(11.0)
                        .color(MUTED),
                );
            } else {
                ui.label(RichText::new("等待画面…（首帧约 1 秒）").color(MUTED));
            }
        }
    }

    fn kvm_body(&mut self, ui: &mut egui::Ui) {
        if ui
            .checkbox(
                &mut self.kvm_enabled_edit,
                "启用跨设备鼠标 / 键盘（KVM，仅 Windows）",
            )
            .changed()
        {
            // Toggle live — no restart (edge changes still need the button below).
            self.handle.set_kvm_enabled(self.kvm_enabled_edit);
        }
        ui.label(
            RichText::new("一套键鼠控制两台电脑：把光标推到屏幕边缘即可越界，键盘随行。两端都要启用。开关即时生效、无需重启。")
                .size(12.5)
                .color(MUTED),
        );
        ui.add_space(10.0);

        let (status, active) = {
            let s = self.shared.lock().unwrap();
            (s.kvm_status.clone(), s.kvm_active)
        };
        if self.kvm_enabled_edit {
            let txt = if status.is_empty() { "就绪".to_string() } else { status };
            let (fg, bg) = if active { (ACCENT, ACCENT_SOFT) } else { (GOOD, GOOD_SOFT) };
            badge(ui, &format!("状态：{txt}"), fg, bg);
            ui.add_space(12.0);
        }

        ui.label(RichText::new("屏幕布局").size(14.0).strong().color(INK));
        ui.label(
            RichText::new("拖动方块，把「对端」摆到它相对本机的真实方位；方块大小按各自分辨率成比例。")
                .size(12.0)
                .color(MUTED),
        );
        ui.add_space(8.0);

        let peer = {
            let s = self.shared.lock().unwrap();
            s.kvm_peer_screen.map(|(w, h)| (w, h, s.kvm_peer_name.clone()))
        };
        self.kvm_layout_editor(ui, peer);

        let edge = infer_edge(self.kvm_local_n, self.kvm_peer_n);
        self.kvm_edge_edit = Some(edge);
        // Push our arrangement to the peer so it mirrors it (and stays in sync).
        if self.kvm_edge_sent != Some(edge) {
            self.handle.set_kvm_layout(edge);
            self.kvm_edge_sent = Some(edge);
        }
        ui.add_space(10.0);
        ui.label(
            RichText::new(format!(
                "→ 对端在本机的 {}，把鼠标移到该边缘即可越界过去。",
                edge_label(Some(edge))
            ))
            .size(13.5)
            .color(INK),
        );
        ui.add_space(6.0);
        ui.label(
            RichText::new(format!(
                "📎 跨屏拖文件：连上对端后，屏幕{}边缘会出现一条细条；把文件拖到它上面松手，即发送给对端。",
                edge_label(Some(edge))
            ))
            .size(12.5)
            .color(ACCENT),
        );

        ui.add_space(14.0);
        if primary_button(ui, "💾  保存并重启 Ferry").clicked() {
            self.save_and_restart();
        }
        ui.add_space(4.0);
        ui.label(
            RichText::new("方向会自动同步到另一台（无需在对端重复设置）；启用 / 方向变更需两台都重启生效。")
                .size(11.5)
                .color(MUTED),
        );

        ui.add_space(12.0);
        ui.label(RichText::new("说明与限制").size(12.5).strong().color(MUTED));
        for line in [
            "• 对等模型：两台都能主动越界；在被控机上动一下本机鼠标即可夺回控制权。",
            "• v1 仅支持单显示器、相同 / 相近 DPI；多屏与混合 DPI 暂未适配。",
            "• 无法控制 UAC / 锁屏等安全桌面，独占全屏游戏也可能无效（Windows 限制）。",
        ] {
            ui.label(RichText::new(line).size(11.5).color(MUTED));
        }
    }

    fn kvm_layout_editor(&mut self, ui: &mut egui::Ui, peer: Option<(u32, u32, String)>) {
        use egui::{vec2, CornerRadius, Sense, Stroke, StrokeKind};

        let avail_w = ui.available_width().min(640.0);
        let (canvas, _) = ui.allocate_exact_size(vec2(avail_w, 270.0), Sense::hover());
        let painter = ui.painter_at(canvas);
        painter.rect_filled(canvas, CornerRadius::same(10), APP_BG);
        painter.rect_stroke(
            canvas,
            CornerRadius::same(10),
            Stroke::new(1.0, BORDER),
            StrokeKind::Inside,
        );

        let (lw, lh) = self.local_screen;
        let (pw, ph, pname, connected) = match &peer {
            Some((w, h, n)) => (*w, *h, n.clone(), true),
            None => (lw, lh, "对端".to_string(), false),
        };
        let (lwf, lhf) = (lw.max(1) as f32, lh.max(1) as f32);
        let (pwf, phf) = (pw.max(1) as f32, ph.max(1) as f32);

        let scale = ((canvas.height() * 0.42) / lhf.max(phf))
            .min((canvas.width() * 0.34) / lwf.max(pwf));
        let local_sz = vec2(lwf * scale, lhf * scale);
        let peer_sz = vec2(pwf * scale, phf * scale);

        let local_sub = format!("{} · {}×{}", self.device_name, lw, lh);
        let peer_sub = if connected {
            format!("{} · {}×{}", pname, pw, ph)
        } else {
            "未连接（暂按本机尺寸显示）".to_string()
        };

        let lrect = kvm_box_rect(ui, canvas, &mut self.kvm_local_n, local_sz, "kvm_local_box");
        let prect = kvm_box_rect(ui, canvas, &mut self.kvm_peer_n, peer_sz, "kvm_peer_box");

        let link = if connected { ACCENT } else { Color32::from_rgb(189, 192, 198) };
        painter.line_segment([lrect.center(), prect.center()], Stroke::new(2.0, link));
        draw_screen_box(&painter, lrect, ACCENT_SOFT, ACCENT, "本机", &local_sub);
        draw_screen_box(&painter, prect, CARD, MUTED, "对端", &peer_sub);
    }

    fn settings_body(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("settings")
            .num_columns(2)
            .spacing([12.0, 10.0])
            .show(ui, |ui| {
                ui.label(RichText::new("设备名").color(MUTED));
                ui.text_edit_singleline(&mut self.name_edit);
                ui.end_row();

                ui.label(RichText::new("配对码").color(MUTED));
                ui.text_edit_singleline(&mut self.room_edit);
                ui.end_row();

                ui.label(RichText::new("端口").color(MUTED));
                ui.add(egui::TextEdit::singleline(&mut self.port_edit).desired_width(110.0));
                ui.end_row();

                ui.label(RichText::new("接收目录").color(MUTED));
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.download_edit).desired_width(250.0));
                    if ui.button("选择…").clicked() {
                        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                            self.download_edit = dir.display().to_string();
                        }
                    }
                });
                ui.end_row();
            });
        ui.add_space(14.0);
        if primary_button(ui, "💾  保存并重启 Ferry").clicked() {
            self.save_and_restart();
        }
        ui.add_space(4.0);
        ui.label(
            RichText::new("更改设备名 / 配对码 / 端口 / 目录需重启生效。")
                .size(11.5)
                .color(MUTED),
        );

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if ui.button("📂 打开日志目录").clicked() {
                if let Some(dir) = ferry_core::log_dir() {
                    let _ = open::that(dir);
                }
            }
            if ferry_core::is_registered() {
                if ui.button("移除右键菜单").clicked() {
                    let _ = ferry_core::unregister_send_menu();
                }
            } else if ui.button("添加「用 Ferry 发送」右键菜单").clicked() {
                let _ = ferry_core::register_send_menu();
            }
        });
    }
}

impl eframe::App for FerryApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let peer_count = self.shared.lock().unwrap().peers.len();

        // Mirror a layout pushed from the peer (keeps both arrangements in sync).
        if let Some(edge) = self.shared.lock().unwrap().kvm_layout_in.take() {
            self.kvm_edge_edit = Some(edge);
            let (l, p) = default_layout(Some(edge));
            self.kvm_local_n = l;
            self.kvm_peer_n = p;
            self.kvm_edge_sent = Some(edge); // don't echo it back
        }

        self.trust_modal(ui.ctx());

        egui::Panel::left("nav")
            .resizable(false)
            .exact_size(188.0)
            .frame(egui::Frame::new().fill(SIDEBAR_BG).inner_margin(Margin::same(14)))
            .show_inside(ui, |ui| self.sidebar(ui, peer_count));

        egui::Panel::bottom("log")
            .resizable(true)
            .min_size(96.0)
            .frame(egui::Frame::new().fill(SIDEBAR_BG).inner_margin(Margin::symmetric(18, 10)))
            .show_inside(ui, |ui| self.log_bar(ui));

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(APP_BG).inner_margin(Margin::same(20)))
            .show_inside(ui, |ui| self.content(ui));
    }
}

// --- reusable widgets ------------------------------------------------------

fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(18))
        .shadow(egui::epaint::Shadow {
            offset: [0, 2],
            blur: 12,
            spread: 0,
            color: Color32::from_black_alpha(16),
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
    ui.add_space(12.0);
}

/// A dim, non-clickable section header in the sidebar.
fn nav_header(ui: &mut egui::Ui, label: &str) {
    ui.add_space(8.0);
    ui.label(RichText::new(label).size(11.0).strong().color(MUTED));
    ui.add_space(2.0);
}

fn nav_item(ui: &mut egui::Ui, selected: bool, label: &str) -> bool {
    let color = if selected { ACCENT } else { INK };
    let text = RichText::new(label).size(14.5).color(color);
    let text = if selected { text.strong() } else { text };
    ui.add_sized(
        [ui.available_width(), 36.0],
        egui::Button::selectable(selected, text),
    )
    .clicked()
}

fn badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(9, 4))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(fg).size(12.5).strong());
        });
}

fn primary_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(egui::Button::new(RichText::new(text).color(Color32::WHITE).strong()).fill(ACCENT))
}

fn reveal(path: &Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer")
            .arg(format!("/select,{}", path.display()))
            .spawn();
    }
    #[cfg(not(windows))]
    {
        if let Some(parent) = path.parent() {
            let _ = open::that(parent);
        }
    }
}

fn edge_label(edge: Option<KvmEdge>) -> &'static str {
    match edge {
        Some(KvmEdge::Left) => "左侧",
        Some(KvmEdge::Right) => "右侧",
        Some(KvmEdge::Top) => "上方",
        Some(KvmEdge::Bottom) => "下方",
        None => "（未选）",
    }
}

/// Default normalized box centers for an edge (local, peer).
fn default_layout(edge: Option<KvmEdge>) -> (egui::Vec2, egui::Vec2) {
    use egui::vec2;
    match edge {
        Some(KvmEdge::Left) => (vec2(0.68, 0.5), vec2(0.30, 0.5)),
        Some(KvmEdge::Right) | None => (vec2(0.32, 0.5), vec2(0.70, 0.5)),
        Some(KvmEdge::Top) => (vec2(0.5, 0.68), vec2(0.5, 0.30)),
        Some(KvmEdge::Bottom) => (vec2(0.5, 0.32), vec2(0.5, 0.70)),
    }
}

/// Which edge the peer sits on, from the two boxes' relative positions.
fn infer_edge(local: egui::Vec2, peer: egui::Vec2) -> KvmEdge {
    let dx = peer.x - local.x;
    let dy = peer.y - local.y;
    if dx.abs() >= dy.abs() {
        if dx >= 0.0 { KvmEdge::Right } else { KvmEdge::Left }
    } else if dy >= 0.0 {
        KvmEdge::Bottom
    } else {
        KvmEdge::Top
    }
}

/// Place a draggable screen box: clamp its normalized center inside the canvas,
/// apply this frame's drag, and return its pixel rect.
fn kvm_box_rect(
    ui: &egui::Ui,
    canvas: egui::Rect,
    center_n: &mut egui::Vec2,
    size: egui::Vec2,
    id_src: &str,
) -> egui::Rect {
    let hx = ((size.x * 0.5 + 6.0) / canvas.width()).min(0.49);
    let hy = ((size.y * 0.5 + 6.0) / canvas.height()).min(0.49);
    let clamp = |c: &mut egui::Vec2| {
        c.x = c.x.clamp(hx, 1.0 - hx);
        c.y = c.y.clamp(hy, 1.0 - hy);
    };
    clamp(center_n);

    let to_rect = |c: egui::Vec2| {
        let center = egui::pos2(
            canvas.min.x + c.x * canvas.width(),
            canvas.min.y + c.y * canvas.height(),
        );
        egui::Rect::from_center_size(center, size)
    };

    let resp = ui.interact(to_rect(*center_n), egui::Id::new(id_src), egui::Sense::drag());
    if resp.dragged() {
        let d = resp.drag_delta();
        center_n.x += d.x / canvas.width();
        center_n.y += d.y / canvas.height();
        clamp(center_n);
    }
    let _ = resp.on_hover_cursor(egui::CursorIcon::Grab);
    to_rect(*center_n)
}

fn draw_screen_box(
    painter: &egui::Painter,
    rect: egui::Rect,
    fill: Color32,
    stroke: Color32,
    title: &str,
    sub: &str,
) {
    use egui::{vec2, Align2, CornerRadius, FontId, Stroke, StrokeKind};
    painter.rect_filled(rect, CornerRadius::same(8), fill);
    painter.rect_stroke(rect, CornerRadius::same(8), Stroke::new(2.0, stroke), StrokeKind::Inside);
    painter.text(
        rect.center() - vec2(0.0, 9.0),
        Align2::CENTER_CENTER,
        title,
        FontId::proportional(14.0),
        INK,
    );
    painter.text(
        rect.center() + vec2(0.0, 11.0),
        Align2::CENTER_CENTER,
        sub,
        FontId::proportional(10.5),
        MUTED,
    );
}

fn human(done: u64, total: u64) -> String {
    fn mb(n: u64) -> f64 {
        n as f64 / 1_048_576.0
    }
    if total >= 1_048_576 {
        format!("{:.1}/{:.1} MB", mb(done), mb(total))
    } else {
        format!("{}/{} KB", done / 1024, total / 1024)
    }
}

/// A 64x64 rounded indigo app icon with a white "F".
fn make_app_icon() -> egui::IconData {
    const S: i32 = 64;
    const R: i32 = 14;
    let mut rgba = Vec::with_capacity((S * S * 4) as usize);
    for y in 0..S {
        for x in 0..S {
            let cx = x.clamp(R, S - 1 - R);
            let cy = y.clamp(R, S - 1 - R);
            let (dx, dy) = (x - cx, y - cy);
            if dx * dx + dy * dy > R * R {
                rgba.extend_from_slice(&[0, 0, 0, 0]); // rounded-corner transparency
                continue;
            }
            let vbar = (20..28).contains(&x) && (16..48).contains(&y);
            let top = (20..46).contains(&x) && (16..24).contains(&y);
            let mid = (20..40).contains(&x) && (29..37).contains(&y);
            if vbar || top || mid {
                rgba.extend_from_slice(&[255, 255, 255, 255]);
            } else {
                rgba.extend_from_slice(&[79, 70, 229, 255]);
            }
        }
    }
    egui::IconData {
        rgba,
        width: S as u32,
        height: S as u32,
    }
}

fn install_theme(ctx: &egui::Context) {
    let mut style = (*ctx.global_style()).clone();
    let mut v = egui::Visuals::light();

    v.override_text_color = Some(INK);
    v.panel_fill = APP_BG;
    v.window_fill = CARD;
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.extreme_bg_color = Color32::WHITE;
    v.faint_bg_color = CHIP_BG;
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = ACCENT_SOFT;
    v.selection.stroke = Stroke::new(1.0, ACCENT);

    let radius = CornerRadius::same(8);
    let states = [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ];
    for w in states {
        w.corner_radius = radius;
        w.fg_stroke = Stroke::new(1.0, INK);
        w.bg_stroke = Stroke::new(1.0, BORDER);
    }
    v.widgets.inactive.weak_bg_fill = CHIP_BG;
    v.widgets.inactive.bg_fill = CHIP_BG;
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(235, 236, 240);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(205, 208, 214));
    v.widgets.active.weak_bg_fill = Color32::from_rgb(224, 226, 232);

    style.visuals = v;
    style.spacing.item_spacing = egui::vec2(8.0, 10.0);
    style.spacing.button_padding = egui::vec2(12.0, 8.0);
    style.spacing.interact_size.y = 30.0;

    use egui::TextStyle::{Body, Button, Heading, Monospace, Small};
    style.text_styles = [
        (Heading, FontId::proportional(19.0)),
        (Body, FontId::proportional(14.5)),
        (Button, FontId::proportional(14.5)),
        (Monospace, FontId::monospace(13.0)),
        (Small, FontId::proportional(11.5)),
    ]
    .into_iter()
    .collect();

    ctx.set_global_style(style);
}

fn install_cjk_font(ctx: &egui::Context) {
    const CANDIDATES: &[&str] = &[
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
        r"C:\Windows\Fonts\Deng.ttf",
    ];
    let Some(bytes) = CANDIDATES.iter().find_map(|p| std::fs::read(p).ok()) else {
        tracing::warn!("no CJK font found; Chinese text may not render");
        return;
    };

    let mut fonts = egui::FontDefinitions::default();
    fonts
        .font_data
        .insert("cjk".to_owned(), Arc::new(egui::FontData::from_owned(bytes)));
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "cjk".to_owned());
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .push("cjk".to_owned());

    // A monochrome symbol font as a last-resort fallback so UI glyphs the other
    // fonts lack (✓ ✗ 📋 📄 🗑 🔌 …) render instead of showing tofu boxes.
    const SYMBOLS: &[&str] = &[
        r"C:\Windows\Fonts\seguisym.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
    ];
    if let Some(sym) = SYMBOLS.iter().find_map(|p| std::fs::read(p).ok()) {
        fonts
            .font_data
            .insert("symbols".to_owned(), Arc::new(egui::FontData::from_owned(sym)));
        for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts.families.entry(fam).or_default().push("symbols".to_owned());
        }
    }
    ctx.set_fonts(fonts);
}

