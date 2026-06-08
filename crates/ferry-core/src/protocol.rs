use crate::device::DeviceInfo;
use serde::{Deserialize, Serialize};

/// mDNS service type Ferry advertises and browses for.
pub const SERVICE_TYPE: &str = "_ferry._tcp.local.";

/// Wire protocol version; peers must agree.
pub const PROTOCOL_VERSION: u32 = 12;

/// What an incoming file transfer is for.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TransferKind {
    /// A one-off file send; saved into the receiver's download directory.
    Download,
    /// A folder-sync file; placed at `rel_path` under the receiver's sync directory.
    Sync { rel_path: String },
    /// Bytes pulled for a clipboard "paste"; staged in a temp dir on the receiver.
    Clipboard { offer_id: u64 },
    /// A cross-screen drag (KVM): staged in a temp dir, then re-dragged on drop.
    Drag { drag_id: u64 },
}

/// One file advertised by a clipboard copy.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipFile {
    pub name: String,
    pub size: u64,
}

/// One rsync-style delta op: reuse the receiver's own blocks, or insert literals.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DeltaOp {
    /// Copy `count` consecutive blocks from the receiver's old file, starting at
    /// block `index` (each block is the delta's `block_size`).
    Copy { index: u32, count: u32 },
    /// Literal bytes that aren't in the old file.
    Data(Vec<u8>),
}

/// Remote desktop: the pixels of one changed tile. Either a JPEG blob or — when
/// the whole tile is a single color (flat backgrounds, padding) — a 3-byte fill,
/// which saves the ~1–2 KB a JPEG of the same area would cost.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TilePayload {
    /// JPEG-encoded RGB for the tile.
    Jpeg(Vec<u8>),
    /// The tile is uniformly this RGB color.
    Solid([u8; 3]),
}

/// Remote desktop: one changed tile at (x,y) of size (w,h) with its payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenTileData {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub payload: TilePayload,
}

/// Which edge of *this* screen the KVM neighbour sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KvmEdge {
    Left,
    Right,
    Top,
    Bottom,
}

impl KvmEdge {
    /// The edge on the neighbour that faces back toward us.
    pub fn opposite(self) -> KvmEdge {
        match self {
            KvmEdge::Left => KvmEdge::Right,
            KvmEdge::Right => KvmEdge::Left,
            KvmEdge::Top => KvmEdge::Bottom,
            KvmEdge::Bottom => KvmEdge::Top,
        }
    }
}

/// A message exchanged between two connected peers (encrypted on the wire).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Message {
    /// Sent immediately after connecting, to identify the peer.
    Hello { version: u32, device: DeviceInfo },
    /// A text clipboard update. `hash` is BLAKE3(content), used to suppress echo.
    ClipboardText { hash: [u8; 32], text: String },
    /// An image clipboard update; `png` is the PNG-encoded image.
    ClipboardImage {
        hash: [u8; 32],
        width: u32,
        height: u32,
        png: Vec<u8>,
    },
    /// Announces a file transfer. `hash` is BLAKE3 of the whole file and doubles
    /// as the transfer's stable identity for resuming.
    FileOffer {
        id: u64,
        name: String,
        size: u64,
        hash: [u8; 32],
        kind: TransferKind,
    },
    /// Receiver -> sender: resume this transfer from byte `offset`.
    FileResume { id: u64, offset: u64 },
    /// A chunk of a file transfer. When `compressed`, `data` is DEFLATE-compressed
    /// (the sender only sets this when it actually shrank the chunk).
    FileChunk { id: u64, data: Vec<u8>, compressed: bool },
    /// Marks the end of a file transfer (verification uses the offer's hash).
    FileEnd { id: u64 },
    /// Abort an in-progress transfer; the receiver drops its partial file.
    FileCancel { id: u64 },
    /// Folder sync: a file was deleted; remove `rel_path` under the sync directory.
    SyncDelete { rel_path: String },
    /// Folder sync: sender's current file index (rel_path -> content hash), sent
    /// on connect so the receiver can pull files it's missing.
    SyncIndex { entries: Vec<(String, [u8; 32])> },
    /// Folder sync: please send the file at `rel_path` (a missing file on pull).
    SyncRequest { rel_path: String },
    /// Folder sync (push): sender announces a changed/new file is available. The
    /// receiver decides whether to pull it whole (`SyncRequest`) or via a delta
    /// (`SyncDeltaSig`) when it already has an older copy.
    SyncOffer { rel_path: String, hash: [u8; 32], size: u64 },
    /// Folder sync (delta): receiver → sender, "I have an old copy; here are my
    /// block signatures, send me a delta that rebuilds `target`."
    SyncDeltaSig {
        rel_path: String,
        target: [u8; 32],
        block_size: u32,
        sigs: Vec<(u32, [u8; 16])>,
    },
    /// Folder sync (delta): sender → receiver, ops that rebuild the file from the
    /// receiver's old blocks. `target` is the hash the result must verify against.
    SyncDeltaOps {
        rel_path: String,
        target: [u8; 32],
        block_size: u32,
        ops: Vec<DeltaOp>,
    },
    /// A peer copied files to its clipboard; advertise them (no bytes yet).
    ClipOffer { id: u64, files: Vec<ClipFile> },
    /// A peer pasted; pull the previously offered files now.
    ClipPull { id: u64 },
    /// KVM: announce capability + screen geometry (sent after Hello).
    KvmHello { enabled: bool, edge: KvmEdge, screen_w: u32, screen_h: u32 },
    /// KVM: take control; cursor enters at `y_norm` (0..=65535 of our height).
    KvmEnter { y_norm: u16 },
    /// KVM: relative mouse motion.
    KvmMouseMove { dx: i32, dy: i32 },
    /// KVM: a mouse button changed (0=L 1=R 2=M 3=X1 4=X2).
    KvmMouseButton { button: u8, down: bool },
    /// KVM: wheel motion in WHEEL_DELTA units (signed; dx=horizontal).
    KvmWheel { dx: i16, dy: i16 },
    /// KVM: a key changed, by hardware scancode (+extended-key flag).
    KvmKey { scancode: u16, extended: bool, down: bool },
    /// KVM: hand control back; the receiver releases anything still held.
    KvmLeave,
    /// KVM: peer is seizing control (its own physical input was used).
    KvmSeize,
    /// KVM cross-screen drag: a drag is crossing over; expect `files` shortly as
    /// `TransferKind::Drag`. The receiver starts a synthetic drag that drops them
    /// at the cursor when the (forwarded) mouse button is released.
    KvmDragStart { drag_id: u64, files: Vec<(String, u64)> },
    /// KVM layout sync: sender says the peer (you) sits on the sender's `edge`
    /// side; the receiver mirrors it (placing the sender on `edge.opposite()`).
    KvmLayout { edge: KvmEdge },
    /// Remote desktop: viewer → host, start streaming `monitor` at `fps` /
    /// `max_w` width / `quality`. `codec`: 0 = JPEG tiles, 1 = H.264 (host falls
    /// back to tiles if its encoder won't start).
    ScreenStart { monitor: u32, fps: u8, max_w: u32, quality: u8, codec: u8 },
    /// Remote desktop: viewer → host, stop streaming.
    ScreenStop,
    /// Remote desktop: host → viewer, how many monitors it has (for the picker).
    ScreenInfo { monitors: u32 },
    /// Remote desktop: host → viewer, a new frame's dimensions (re-alloc buffer).
    ScreenBegin { w: u32, h: u32 },
    /// Remote desktop: host → viewer, all tiles that changed this frame, batched
    /// into one message (one seal + one flush instead of per-tile overhead).
    ScreenTiles { tiles: Vec<ScreenTileData> },
    /// Remote desktop (H.264): host → viewer, a new H.264 stream is starting at
    /// these dims — (re)create the decoder.
    ScreenVideoBegin { w: u32, h: u32 },
    /// Remote desktop (H.264): host → viewer, one encoded access unit.
    ScreenVideo { key: bool, data: Vec<u8> },
    /// Remote desktop: viewer → host, move the cursor to an absolute position
    /// (normalized 0..=65535 of the host screen).
    ScreenMouseMove { x_norm: u16, y_norm: u16 },
    /// Remote desktop: viewer → host, a mouse button changed (0=L 1=R 2=M).
    ScreenMouseButton { button: u8, down: bool },
    /// Remote desktop: viewer → host, wheel motion (WHEEL_DELTA units).
    ScreenWheel { dx: i16, dy: i16 },
    /// Remote desktop: viewer → host, a key changed by Windows virtual-key code.
    ScreenKey { vk: u16, down: bool },
    /// Remote desktop: viewer → host, type unicode text (punctuation / IME).
    ScreenText { text: String },
    /// Keepalive (reserved for future use).
    Ping,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_message_roundtrips_through_postcard() {
        let msg = Message::ClipboardText {
            hash: [7u8; 32],
            text: "héllo 你好 🦀".to_string(),
        };
        let bytes = postcard::to_stdvec(&msg).unwrap();
        let back: Message = postcard::from_bytes(&bytes).unwrap();
        match back {
            Message::ClipboardText { hash, text } => {
                assert_eq!(hash, [7u8; 32]);
                assert_eq!(text, "héllo 你好 🦀");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn file_offer_roundtrips_with_sync_kind() {
        let msg = Message::FileOffer {
            id: 42,
            name: "report.pdf".into(),
            size: 1234,
            hash: [9u8; 32],
            kind: TransferKind::Sync {
                rel_path: "docs/report.pdf".into(),
            },
        };
        let bytes = postcard::to_stdvec(&msg).unwrap();
        let back: Message = postcard::from_bytes(&bytes).unwrap();
        match back {
            Message::FileOffer { id, name, size, hash, kind } => {
                assert_eq!(id, 42);
                assert_eq!(name, "report.pdf");
                assert_eq!(size, 1234);
                assert_eq!(hash, [9u8; 32]);
                assert!(matches!(kind, TransferKind::Sync { rel_path } if rel_path == "docs/report.pdf"));
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn kvm_messages_roundtrip() {
        let msgs = vec![
            Message::KvmHello {
                enabled: true,
                edge: KvmEdge::Right,
                screen_w: 1920,
                screen_h: 1080,
            },
            Message::KvmEnter { y_norm: 32768 },
            Message::KvmMouseMove { dx: -3, dy: 7 },
            Message::KvmMouseButton { button: 1, down: true },
            Message::KvmWheel { dx: 0, dy: -1 },
            Message::KvmKey { scancode: 0x1E, extended: false, down: true },
            Message::KvmLeave,
            Message::KvmSeize,
            Message::KvmDragStart {
                drag_id: 5,
                files: vec![("a.txt".into(), 10), ("b.png".into(), 2048)],
            },
            Message::KvmLayout { edge: KvmEdge::Top },
        ];
        for m in msgs {
            let bytes = postcard::to_stdvec(&m).unwrap();
            let _back: Message = postcard::from_bytes(&bytes).unwrap();
        }
    }

    #[test]
    fn screen_tiles_roundtrip_jpeg_and_solid() {
        let msg = Message::ScreenTiles {
            tiles: vec![
                ScreenTileData { x: 0, y: 0, w: 256, h: 256, payload: TilePayload::Solid([10, 20, 30]) },
                ScreenTileData { x: 256, y: 0, w: 64, h: 256, payload: TilePayload::Jpeg(vec![0xFF, 0xD8, 1, 2, 3]) },
            ],
        };
        let bytes = postcard::to_stdvec(&msg).unwrap();
        let back: Message = postcard::from_bytes(&bytes).unwrap();
        match back {
            Message::ScreenTiles { tiles } => {
                assert_eq!(tiles.len(), 2);
                assert!(matches!(tiles[0].payload, TilePayload::Solid([10, 20, 30])));
                assert_eq!(tiles[0].w, 256);
                assert!(matches!(&tiles[1].payload, TilePayload::Jpeg(j) if j == &[0xFF, 0xD8, 1, 2, 3]));
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn sync_delta_messages_roundtrip() {
        let sig = Message::SyncDeltaSig {
            rel_path: "logs/app.log".into(),
            target: [3u8; 32],
            block_size: 4096,
            sigs: vec![(123, [1u8; 16]), (456, [2u8; 16])],
        };
        let back: Message = postcard::from_bytes(&postcard::to_stdvec(&sig).unwrap()).unwrap();
        assert!(matches!(back, Message::SyncDeltaSig { block_size: 4096, .. }));

        let ops = Message::SyncDeltaOps {
            rel_path: "logs/app.log".into(),
            target: [3u8; 32],
            block_size: 4096,
            ops: vec![DeltaOp::Copy { index: 0, count: 5 }, DeltaOp::Data(vec![9, 8, 7])],
        };
        let back: Message = postcard::from_bytes(&postcard::to_stdvec(&ops).unwrap()).unwrap();
        match back {
            Message::SyncDeltaOps { ops, .. } => {
                assert!(matches!(ops[0], DeltaOp::Copy { index: 0, count: 5 }));
                assert!(matches!(&ops[1], DeltaOp::Data(d) if d == &[9, 8, 7]));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn file_chunk_compressed_flag_roundtrips() {
        let msg = Message::FileChunk { id: 7, data: vec![1, 2, 3], compressed: true };
        let bytes = postcard::to_stdvec(&msg).unwrap();
        let back: Message = postcard::from_bytes(&bytes).unwrap();
        assert!(matches!(back, Message::FileChunk { id: 7, compressed: true, .. }));
    }

    #[test]
    fn drag_transfer_kind_roundtrips() {
        let msg = Message::FileOffer {
            id: 1,
            name: "x.bin".into(),
            size: 9,
            hash: [0u8; 32],
            kind: TransferKind::Drag { drag_id: 77 },
        };
        let bytes = postcard::to_stdvec(&msg).unwrap();
        let back: Message = postcard::from_bytes(&bytes).unwrap();
        assert!(matches!(
            back,
            Message::FileOffer { kind: TransferKind::Drag { drag_id: 77 }, .. }
        ));
    }
}
