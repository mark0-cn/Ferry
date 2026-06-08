use anyhow::Result;
use ferry_core::{start, Config, EngineEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

/// Custom events that wake the tao event loop.
enum UserEvent {
    Menu(MenuEvent),
    Engine(EngineEvent),
}

fn main() -> Result<()> {
    let _guard = ferry_core::init_logging();

    let config = Config::load_or_create()?;
    let device_name = config.device_name.clone();
    let room = config.room.clone();
    let download_dir = config.download_dir.clone();
    let config_path = Config::config_path().ok();
    tracing::info!("starting Ferry as '{device_name}' in room '{room}'");

    // Start the network + clipboard + file engine; get back command/event handles.
    let (engine, events) = start(config);

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    // Route menu clicks into the loop.
    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(move |e| {
        let _ = menu_proxy.send_event(UserEvent::Menu(e));
    }));

    // Bridge engine events into the loop from a background thread.
    std::thread::Builder::new()
        .name("ferry-event-bridge".into())
        .spawn(move || {
            while let Some(ev) = events.recv() {
                if proxy.send_event(UserEvent::Engine(ev)).is_err() {
                    break;
                }
            }
        })?;

    // Build the tray menu.
    let menu = Menu::new();
    let info_item = MenuItem::new(format!("Ferry · {device_name}"), false, None);
    let room_item = MenuItem::new(format!("配对码：{room}"), false, None);
    let change_code_item = MenuItem::new("更改配对码…", true, None);
    let status_item = MenuItem::new("状态：未连接", false, None);
    let device_submenu = Submenu::new("设备 (0)", true);
    let empty_item = MenuItem::new("（暂无设备）", false, None);
    device_submenu.append(&empty_item)?;
    let send_item = MenuItem::new("发送文件…", true, None);
    let open_recv_item = MenuItem::new("打开接收目录", true, None);
    let open_cfg_item = MenuItem::new("打开配置文件", true, None);
    let open_log_item = MenuItem::new("打开日志目录", true, None);
    let quit_item = MenuItem::new("退出 Ferry", true, None);

    menu.append(&info_item)?;
    menu.append(&room_item)?;
    menu.append(&change_code_item)?;
    menu.append(&status_item)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&device_submenu)?;
    menu.append(&send_item)?;
    menu.append(&open_recv_item)?;
    menu.append(&open_cfg_item)?;
    menu.append(&open_log_item)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&quit_item)?;

    let change_code_id = change_code_item.id().clone();
    let send_id = send_item.id().clone();
    let open_recv_id = open_recv_item.id().clone();
    let open_cfg_id = open_cfg_item.id().clone();
    let open_log_id = open_log_item.id().clone();
    let quit_id = quit_item.id().clone();

    // Keep the tray alive for the whole program (the event loop never returns).
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Ferry — 局域网剪贴板 / 文件共享")
        .with_icon(make_icon())
        .build()?;

    // Mutable UI state owned by the event loop.
    let mut peer_items: Vec<MenuItem> = vec![empty_item];
    let mut current_room = room;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            tao::event::Event::UserEvent(UserEvent::Menu(e)) => {
                let id = e.id;
                if id == quit_id {
                    tracing::info!("quit requested");
                    *control_flow = ControlFlow::Exit;
                } else if id == change_code_id {
                    change_pairing_code(&mut current_room, &room_item, control_flow);
                } else if id == send_id {
                    if let Some(paths) = rfd::FileDialog::new()
                        .set_title("选择要发送的文件")
                        .pick_files()
                    {
                        engine.send_files(paths);
                    }
                } else if id == open_recv_id {
                    let _ = open::that(&download_dir);
                } else if id == open_cfg_id {
                    if let Some(path) = &config_path {
                        let _ = open::that(path);
                    }
                } else if id == open_log_id {
                    if let Some(dir) = ferry_core::log_dir() {
                        let _ = open::that(dir);
                    }
                }
            }
            tao::event::Event::UserEvent(UserEvent::Engine(ev)) => {
                if let EngineEvent::TrustRequest { id, name } = &ev {
                    let res = rfd::MessageDialog::new()
                        .set_title("Ferry — 新设备")
                        .set_description(format!(
                            "设备「{name}」想要连接。\n是你自己的设备吗？\n是 = 自动同步剪贴板/文件夹；否 = 仅手动收发；取消 = 拒绝"
                        ))
                        .set_buttons(rfd::MessageButtons::YesNoCancel)
                        .show();
                    let rel = match res {
                        rfd::MessageDialogResult::Yes => {
                            Some(ferry_core::Relationship::SelfDevice)
                        }
                        rfd::MessageDialogResult::No => Some(ferry_core::Relationship::Contact),
                        _ => None,
                    };
                    engine.set_trust(id.clone(), name.clone(), rel);
                }
                handle_engine_event(
                    ev,
                    &tray,
                    &device_submenu,
                    &mut peer_items,
                    &status_item,
                    &device_name,
                );
            }
            _ => {}
        }
    });
}

/// Prompt for a new pairing code, persist it, and offer to restart.
fn change_pairing_code(current_room: &mut String, room_item: &MenuItem, control_flow: &mut ControlFlow) {
    let Some(input) = tinyfiledialogs::input_box(
        "Ferry 配对码",
        "输入新的配对码（两台设备需一致才能互通）：",
        current_room,
    ) else {
        return;
    };
    let new_room = input.trim().to_string();
    if new_room.is_empty() || new_room == *current_room {
        return;
    }

    match Config::load_or_create() {
        Ok(mut cfg) => {
            cfg.room = new_room.clone();
            if let Err(e) = cfg.save() {
                tracing::warn!("save config: {e}");
            }
        }
        Err(e) => tracing::warn!("load config: {e}"),
    }
    *current_room = new_room.clone();
    room_item.set_text(format!("配对码：{new_room}"));

    let restart = rfd::MessageDialog::new()
        .set_title("Ferry")
        .set_description(format!(
            "配对码已更新为「{new_room}」。\n需要重启 Ferry 才能生效，现在重启吗？"
        ))
        .set_buttons(rfd::MessageButtons::YesNo)
        .show();
    if restart == rfd::MessageDialogResult::Yes {
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe).spawn();
        }
        *control_flow = ControlFlow::Exit;
    }
}

fn handle_engine_event(
    ev: EngineEvent,
    tray: &TrayIcon,
    device_submenu: &Submenu,
    peer_items: &mut Vec<MenuItem>,
    status_item: &MenuItem,
    device_name: &str,
) {
    match ev {
        EngineEvent::Peers(names) => {
            for item in peer_items.drain(..) {
                let _ = device_submenu.remove(&item);
            }
            if names.is_empty() {
                let item = MenuItem::new("（暂无设备）", false, None);
                let _ = device_submenu.append(&item);
                peer_items.push(item);
            } else {
                for name in &names {
                    let item = MenuItem::new(format!("● {name}"), false, None);
                    let _ = device_submenu.append(&item);
                    peer_items.push(item);
                }
            }
            device_submenu.set_text(format!("设备 ({})", names.len()));
            let _ = tray.set_tooltip(Some(format!(
                "Ferry · {device_name} · 已连接 {} 台",
                names.len()
            )));
            status_item.set_text(if names.is_empty() {
                "状态：未连接".to_string()
            } else {
                format!("状态：已连接 {} 台", names.len())
            });
        }
        EngineEvent::FileReceived { name, from, .. } => {
            status_item.set_text(format!("收到 {name} ← {from}"));
            notify("Ferry 收到文件", &format!("{name}（来自 {from}）"));
        }
        EngineEvent::FileSent { name, peers } => {
            status_item.set_text(format!("已发送 {name} → {peers} 台"));
            notify("Ferry 已发送", &format!("{name} → {peers} 台设备"));
        }
        EngineEvent::Progress { label, done, total, .. } => {
            let pct = if total > 0 { done * 100 / total } else { 0 };
            status_item.set_text(format!("{label}  {pct}%"));
        }
        EngineEvent::TrustRequest { .. } => {}
        EngineEvent::TrustList(..) => {}
        EngineEvent::History { .. } => {}
        EngineEvent::KvmStatus { detail, .. } => {
            status_item.set_text(format!("KVM：{detail}"));
        }
        EngineEvent::KvmPeerGeom { .. } => {}
        EngineEvent::KvmLayout { .. } => {}
        // Remote-desktop viewer lives in ferry-gui, not the tray.
        EngineEvent::ScreenInfo { .. }
        | EngineEvent::ScreenBegin { .. }
        | EngineEvent::ScreenTile { .. } => {}
        EngineEvent::Notice(msg) => {
            status_item.set_text(msg);
        }
        EngineEvent::Error(msg) => {
            status_item.set_text(format!("错误：{msg}"));
            notify("Ferry", &msg);
        }
    }
}

fn notify(summary: &str, body: &str) {
    let _ = notify_rust::Notification::new()
        .summary(summary)
        .body(body)
        .show();
}


/// Build a simple 32x32 RGBA tray icon (steel-blue tile with a lighter waterline).
fn make_icon() -> Icon {
    const S: u32 = 32;
    let mut rgba = Vec::with_capacity((S * S * 4) as usize);
    for y in 0..S {
        for x in 0..S {
            let edge = x == 0 || y == 0 || x == S - 1 || y == S - 1;
            let waterline = y >= S - 9 && y <= S - 7;
            let (r, g, b) = if edge {
                (18u8, 28u8, 38u8)
            } else if waterline {
                (225, 232, 240)
            } else {
                (37, 130, 180)
            };
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    Icon::from_rgba(rgba, S, S).expect("icon dimensions are valid")
}
