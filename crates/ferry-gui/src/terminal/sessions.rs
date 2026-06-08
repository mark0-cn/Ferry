//! Saved-session sidebar, new-session form, and connect/open/save flows.
use super::*;

impl TerminalManager {
    /// Left panel: tab strip [会话 | 文件] + collapse, then the active tab's body.
    pub(super) fn left_panel(&mut self, ui: &mut egui::Ui) {
        let ssh_active = self
            .active
            .is_some_and(|i| i < self.tabs.len() && !self.tabs[i].local);
        if !ssh_active && self.left_tab == 1 {
            self.left_tab = 0;
        }
        ui.horizontal(|ui| {
            if ui.selectable_label(self.left_tab == 0, "会话").clicked() {
                self.left_tab = 0;
            }
            if ssh_active && ui.selectable_label(self.left_tab == 1, "文件").clicked() {
                self.left_tab = 1;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("⮜").on_hover_text("收起侧栏").clicked() {
                    self.sidebar_open = false;
                }
            });
        });
        ui.separator();
        if self.left_tab == 1 {
            if let Some(i) = self.active.filter(|&i| i < self.tabs.len() && !self.tabs[i].local) {
                self.ensure_sftp(i);
                self.sftp_view(ui, i);
            } else {
                ui.label(
                    egui::RichText::new("打开一个 SSH 标签后在此浏览文件")
                        .color(Color32::GRAY),
                );
            }
        } else {
            self.session_panel_body(ui);
        }
    }

    /// Open the SFTP session for tab `i` if it isn't connected yet.
    pub(super) fn ensure_sftp(&mut self, i: usize) {
        if self.tabs[i].sftp.is_none() {
            let cfg = self.tabs[i].config.clone();
            self.tabs[i].sftp = Some(ssh::sftp_connect(cfg));
            self.tabs[i].sftp_status = "连接 SFTP…".to_string();
        }
    }

    /// Session list body (search + new/import/local + saved list).
    pub(super) fn session_panel_body(&mut self, ui: &mut egui::Ui) {
        ui.add(
            egui::TextEdit::singleline(&mut self.sess_filter)
                .hint_text("🔍 搜索会话")
                .desired_width(f32::INFINITY),
        );
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if ui.button("➕ 新建").on_hover_text("新建 SSH 连接").clicked() {
                self.active = None;
            }
            if ui.small_button("📥cfg").on_hover_text("导入 ~/.ssh/config").clicked() {
                let n = self.import_sessions(ssh::import_ssh_config());
                self.form.error = format!("导入 {n} 个会话");
            }
            if ui.small_button("📥PuTTY").on_hover_text("导入 PuTTY 会话").clicked() {
                let n = self.import_sessions(ssh::import_putty());
                self.form.error = format!("导入 {n} 个会话");
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("本地:").size(11.0).color(Color32::GRAY));
            if ui.small_button("PowerShell").clicked() {
                self.open_local("PowerShell".to_string(), "powershell.exe".to_string());
            }
            if ui.small_button("CMD").clicked() {
                self.open_local("CMD".to_string(), "cmd.exe".to_string());
            }
            if ui.small_button("WSL").clicked() {
                self.open_local("WSL".to_string(), "wsl.exe".to_string());
            }
        });
        ui.separator();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.saved_session_list(ui);
            });
    }

    /// Render the saved-session list (grouped, or flat when filtering).
    pub(super) fn saved_session_list(&mut self, ui: &mut egui::Ui) {
        if self.saved.is_empty() {
            ui.label(
                egui::RichText::new("还没有保存的会话\n点「➕ 新建」创建")
                    .size(12.0)
                    .color(Color32::GRAY),
            );
            return;
        }
        let filter = self.sess_filter.trim().to_lowercase();
        let mut connect: Option<usize> = None;
        let mut edit: Option<usize> = None;
        let mut delete: Option<usize> = None;
        let mut x11_toggle: Option<usize> = None;
        if !filter.is_empty() {
            for i in 0..self.saved.len() {
                let s = &self.saved[i];
                let hay = format!("{} {} {}", s.name, s.user, s.host).to_lowercase();
                if hay.contains(&filter) {
                    saved_session_row(
                        ui,
                        i,
                        &self.saved[i],
                        &mut connect,
                        &mut edit,
                        &mut delete,
                        &mut x11_toggle,
                    );
                }
            }
        } else {
            let mut groups: Vec<String> = Vec::new();
            for s in &self.saved {
                if !groups.contains(&s.group) {
                    groups.push(s.group.clone());
                }
            }
            groups.sort_by_key(|g| g.is_empty());
            for g in &groups {
                let indices: Vec<usize> = self
                    .saved
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| &s.group == g)
                    .map(|(i, _)| i)
                    .collect();
                if g.is_empty() {
                    for i in indices {
                        saved_session_row(
                            ui,
                            i,
                            &self.saved[i],
                            &mut connect,
                            &mut edit,
                            &mut delete,
                            &mut x11_toggle,
                        );
                    }
                } else {
                    egui::CollapsingHeader::new(format!("📁 {g}"))
                        .default_open(true)
                        .show(ui, |ui| {
                            for i in indices {
                                saved_session_row(
                                    ui,
                                    i,
                                    &self.saved[i],
                                    &mut connect,
                                    &mut edit,
                                    &mut delete,
                                    &mut x11_toggle,
                                );
                            }
                        });
                }
            }
        }
        if let Some(i) = connect {
            self.connect_saved(i);
        }
        if let Some(i) = edit {
            self.fill_form_from(i);
            self.active = None; // show the form in the central area
            self.form.error = format!("正在编辑 \"{}\"，改完点保存会话即可覆盖", self.saved[i].name);
        }
        if let Some(i) = x11_toggle {
            if let Some(s) = self.saved.get_mut(i) {
                s.x11 = !s.x11;
            }
            ssh::save_sessions(&self.saved);
        }
        if let Some(i) = delete {
            self.saved.remove(i);
            ssh::save_sessions(&self.saved);
        }
    }

    pub(super) fn new_session_page(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            // Import / local buttons live in the session sidebar; only mirror them
            // here when the sidebar is collapsed (so nothing's unreachable).
            if !self.sidebar_open {
                ui.horizontal(|ui| {
                    if ui.button("📥 导入 ~/.ssh/config").clicked() {
                        let n = self.import_sessions(ssh::import_ssh_config());
                        self.form.error = format!("从 ssh config 导入了 {n} 个新会话");
                    }
                    if ui.button("📥 导入 PuTTY 会话").clicked() {
                        let n = self.import_sessions(ssh::import_putty());
                        self.form.error = format!("从 PuTTY 导入了 {n} 个新会话（密钥会话以密码方式导入）");
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("💻 本地终端：").strong());
                    if ui.button("PowerShell").clicked() {
                        self.open_local("PowerShell".to_string(), "powershell.exe".to_string());
                    }
                    if ui.button("CMD").clicked() {
                        self.open_local("CMD".to_string(), "cmd.exe".to_string());
                    }
                    if ui.button("WSL").clicked() {
                        self.open_local("WSL".to_string(), "wsl.exe".to_string());
                    }
                });
                ui.add_space(8.0);
            }
            egui::CollapsingHeader::new("⌨ 代码片段（命令面板里可搜索发送到终端）")
                .default_open(false)
                .show(ui, |ui| {
                    let mut del: Option<usize> = None;
                    for (idx, sn) in self.snippets.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if ui.small_button("🗑").clicked() {
                                del = Some(idx);
                            }
                            ui.label(egui::RichText::new(&sn.name).strong());
                            ui.label(
                                egui::RichText::new(&sn.command)
                                    .monospace()
                                    .color(Color32::GRAY),
                            );
                        });
                    }
                    if let Some(idx) = del {
                        self.snippets.remove(idx);
                        ssh::save_snippets(&self.snippets);
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.snip_name)
                                .hint_text("名称")
                                .desired_width(120.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.snip_cmd)
                                .hint_text("命令")
                                .desired_width(260.0),
                        );
                        if ui.button("➕ 添加").clicked() {
                            let name = self.snip_name.trim().to_string();
                            let cmd = self.snip_cmd.trim().to_string();
                            if !name.is_empty() && !cmd.is_empty() {
                                self.snippets.push(Snippet { name, command: cmd });
                                ssh::save_snippets(&self.snippets);
                                self.snip_name.clear();
                                self.snip_cmd.clear();
                            }
                        }
                    });
                });
            ui.add_space(8.0);
            if !self.sidebar_open && !self.saved.is_empty() {
                ui.label(egui::RichText::new("已保存的会话").strong());
                ui.add_space(4.0);
                let mut connect: Option<usize> = None;
                let mut edit: Option<usize> = None;
                let mut delete: Option<usize> = None;
                let mut x11_toggle: Option<usize> = None;
                // Distinct group labels in first-seen order, ungrouped ("") last.
                let mut groups: Vec<String> = Vec::new();
                for s in &self.saved {
                    if !groups.contains(&s.group) {
                        groups.push(s.group.clone());
                    }
                }
                groups.sort_by_key(|g| g.is_empty());
                for g in &groups {
                    let indices: Vec<usize> = self
                        .saved
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| &s.group == g)
                        .map(|(i, _)| i)
                        .collect();
                    if g.is_empty() {
                        for i in indices {
                            saved_session_row(
                                ui,
                                i,
                                &self.saved[i],
                                &mut connect,
                                &mut edit,
                                &mut delete,
                                &mut x11_toggle,
                            );
                        }
                    } else {
                        egui::CollapsingHeader::new(format!("📁 {g}"))
                            .default_open(true)
                            .show(ui, |ui| {
                                for i in indices {
                                    saved_session_row(
                                        ui,
                                        i,
                                        &self.saved[i],
                                        &mut connect,
                                        &mut edit,
                                        &mut delete,
                                        &mut x11_toggle,
                                    );
                                }
                            });
                    }
                }
                if let Some(i) = connect {
                    self.connect_saved(i);
                }
                if let Some(i) = edit {
                    // Load it into the form below; saving with the same name overwrites.
                    self.fill_form_from(i);
                    self.form.error = format!("正在编辑 \"{}\"，改完点保存会话即可覆盖", self.saved[i].name);
                }
                if let Some(i) = x11_toggle {
                    if let Some(s) = self.saved.get_mut(i) {
                        s.x11 = !s.x11;
                    }
                    ssh::save_sessions(&self.saved);
                }
                if let Some(i) = delete {
                    self.saved.remove(i);
                    ssh::save_sessions(&self.saved);
                }
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(10.0);
            }

            ui.label(egui::RichText::new("新建连接").strong());
            ui.add_space(6.0);
            egui::Grid::new("ssh_new_form")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label("名称(可选)");
                    ui.text_edit_singleline(&mut self.form.name);
                    ui.end_row();
                    ui.label("分组(可选)");
                    ui.text_edit_singleline(&mut self.form.group);
                    ui.end_row();
                    ui.label("主机");
                    ui.text_edit_singleline(&mut self.form.host);
                    ui.end_row();
                    ui.label("端口");
                    ui.add(egui::TextEdit::singleline(&mut self.form.port).desired_width(80.0));
                    ui.end_row();
                    ui.label("用户名");
                    ui.text_edit_singleline(&mut self.form.user);
                    ui.end_row();
                    ui.label("认证方式");
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.form.auth, AuthKind::Password, "密码");
                        ui.selectable_value(&mut self.form.auth, AuthKind::Key, "密钥");
                    });
                    ui.end_row();
                    match self.form.auth {
                        AuthKind::Password => {
                            ui.label("密码");
                            ui.add(egui::TextEdit::singleline(&mut self.form.password).password(true));
                            ui.end_row();
                        }
                        AuthKind::Key => {
                            ui.label("私钥文件");
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.form.key_path)
                                        .desired_width(260.0),
                                );
                                if ui.button("浏览…").clicked() {
                                    if let Some(p) = rfd::FileDialog::new().pick_file() {
                                        self.form.key_path = p.display().to_string();
                                    }
                                }
                            });
                            ui.end_row();
                            ui.label("私钥口令(可选)");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.form.passphrase).password(true),
                            );
                            ui.end_row();
                        }
                    }
                    ui.label("保存凭据");
                    ui.checkbox(
                        &mut self.form.save_secret,
                        "保存会话时一并保存密码 / 口令(DPAPI 加密)",
                    );
                    ui.end_row();
                });

            ui.add_space(8.0);
            egui::CollapsingHeader::new("跳板机 / 端口转发 (可选)")
                .default_open(self.form.jump_enabled || !self.form.forwards_text.is_empty())
                .show(ui, |ui| {
                    ui.checkbox(&mut self.form.jump_enabled, "经跳板机连接 (ProxyJump)");
                    if self.form.jump_enabled {
                        egui::Grid::new("ssh_jump_form")
                            .num_columns(2)
                            .spacing([12.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("跳板机主机");
                                ui.text_edit_singleline(&mut self.form.jump_host);
                                ui.end_row();
                                ui.label("端口");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.form.jump_port)
                                        .desired_width(80.0),
                                );
                                ui.end_row();
                                ui.label("用户名");
                                ui.text_edit_singleline(&mut self.form.jump_user);
                                ui.end_row();
                                ui.label("认证方式");
                                ui.horizontal(|ui| {
                                    ui.selectable_value(
                                        &mut self.form.jump_auth,
                                        AuthKind::Password,
                                        "密码",
                                    );
                                    ui.selectable_value(
                                        &mut self.form.jump_auth,
                                        AuthKind::Key,
                                        "密钥",
                                    );
                                });
                                ui.end_row();
                                match self.form.jump_auth {
                                    AuthKind::Password => {
                                        ui.label("密码");
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.form.jump_password)
                                                .password(true),
                                        );
                                        ui.end_row();
                                    }
                                    AuthKind::Key => {
                                        ui.label("私钥文件");
                                        ui.horizontal(|ui| {
                                            ui.add(
                                                egui::TextEdit::singleline(
                                                    &mut self.form.jump_key_path,
                                                )
                                                .desired_width(240.0),
                                            );
                                            if ui.button("浏览…").clicked() {
                                                if let Some(p) = rfd::FileDialog::new().pick_file() {
                                                    self.form.jump_key_path = p.display().to_string();
                                                }
                                            }
                                        });
                                        ui.end_row();
                                        ui.label("私钥口令");
                                        ui.add(
                                            egui::TextEdit::singleline(
                                                &mut self.form.jump_passphrase,
                                            )
                                            .password(true),
                                        );
                                        ui.end_row();
                                    }
                                }
                            });
                    }
                    ui.add_space(6.0);
                    ui.label("端口转发，每行一条：");
                    ui.label(
                        egui::RichText::new(
                            "  L 本地:目标主机:目标端口   (-L 本地转发)\n  \
                             R 远端:目标主机:目标端口   (-R 远程转发)\n  \
                             D 本地端口                 (-D 动态 SOCKS5)",
                        )
                        .size(11.5)
                        .color(Color32::GRAY),
                    );
                    ui.add(
                        egui::TextEdit::multiline(&mut self.form.forwards_text)
                            .hint_text("例如  L 8080:127.0.0.1:80")
                            .desired_rows(3)
                            .desired_width(360.0)
                            .font(egui::TextStyle::Monospace),
                    );
                });

            ui.add_space(8.0);
            egui::CollapsingHeader::new("连接后自动执行 (登录脚本，可选)")
                .default_open(!self.form.on_connect.is_empty())
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new("每行一条命令，连接成功后自动发送到终端：")
                            .size(11.5)
                            .color(Color32::GRAY),
                    );
                    ui.add(
                        egui::TextEdit::multiline(&mut self.form.on_connect)
                            .hint_text("例如\ncd /var/log\ntail -f syslog")
                            .desired_rows(3)
                            .desired_width(360.0)
                            .font(egui::TextStyle::Monospace),
                    );
                });

            ui.add_space(6.0);
            ui.checkbox(&mut self.form.x11, "🖼 X11 转发（运行远程图形程序）")
                .on_hover_text(
                    "需本机运行 X 服务器（VcXsrv / Xming / X410）并关闭访问控制\n\
                     （VcXsrv 勾选 Disable access control）。转发到 127.0.0.1:6000 (DISPLAY :0)。",
                );

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("🔌  连接").clicked() {
                    self.connect_from_form();
                }
                if ui.button("💾  保存会话").clicked() {
                    self.save_from_form();
                }
            });
            if !self.form.error.is_empty() {
                ui.add_space(6.0);
                ui.label(egui::RichText::new(&self.form.error).color(Color32::from_rgb(200, 60, 60)));
            }
        });
    }

    pub(super) fn fill_form_from(&mut self, i: usize) {
        let s = self.saved[i].clone();
        self.form.name = s.name;
        self.form.group = s.group;
        self.form.host = s.host;
        self.form.port = s.port.to_string();
        self.form.user = s.user;
        self.form.auth = s.auth;
        self.form.key_path = s.key_path;
        self.form.password = ssh::decrypt_secret(&s.password_enc).unwrap_or_default();
        self.form.passphrase = ssh::decrypt_secret(&s.passphrase_enc).unwrap_or_default();
        self.form.save_secret = true;
        self.form.jump_enabled = !s.jump_host.trim().is_empty();
        self.form.jump_host = s.jump_host;
        self.form.jump_port = if s.jump_port == 0 { "22".to_string() } else { s.jump_port.to_string() };
        self.form.jump_user = s.jump_user;
        self.form.jump_auth = s.jump_auth;
        self.form.jump_key_path = s.jump_key_path;
        self.form.jump_password = ssh::decrypt_secret(&s.jump_password_enc).unwrap_or_default();
        self.form.jump_passphrase = ssh::decrypt_secret(&s.jump_passphrase_enc).unwrap_or_default();
        self.form.forwards_text = forwards_to_text(&s.forwards);
        self.form.on_connect = s.on_connect;
        self.form.x11 = s.x11;
    }

    /// One-click connect a saved session using its stored (encrypted) secret.
    pub(super) fn connect_saved(&mut self, i: usize) {
        let s = self.saved[i].clone();
        let auth = match s.auth {
            AuthKind::Password => match ssh::decrypt_secret(&s.password_enc) {
                Some(pw) => SshAuth::Password(pw),
                None => {
                    self.fill_form_from(i);
                    self.form.error = "该会话未保存密码,请填密码后点连接".to_string();
                    return;
                }
            },
            AuthKind::Key => {
                if s.key_path.trim().is_empty() {
                    self.fill_form_from(i);
                    return;
                }
                SshAuth::Key {
                    path: std::path::PathBuf::from(&s.key_path),
                    passphrase: ssh::decrypt_secret(&s.passphrase_enc),
                }
            }
        };
        let jump = saved_jump(&s);
        let forwards = s.forwards.clone();
        let cfg = SshConfig {
            host: s.host,
            port: s.port,
            user: s.user,
            auth,
            jump,
            x11: s.x11,
        };
        self.open_tab(s.name, cfg, forwards);
        if let Some(last) = self.tabs.last_mut() {
            last.on_connect = s.on_connect;
        }
    }

    pub(super) fn open_tab(&mut self, title: String, cfg: SshConfig, forwards: Vec<ForwardSpec>) {
        let (cols, rows) = (80u16, 24u16);
        let tunnel = if forwards.is_empty() {
            None
        } else {
            Some(ssh::tunnel_connect(cfg.clone(), forwards.clone()))
        };
        let handle = ssh::connect(cfg.clone(), cols, rows);
        self.push_session(title, cfg, handle, forwards, tunnel, false, String::new());
    }

    /// Open a local shell tab (cmd / PowerShell / WSL).
    pub(super) fn open_local(&mut self, title: String, program: String) {
        let (cols, rows) = (80u16, 24u16);
        let handle = ssh::connect_local(program.clone(), cols, rows);
        let cfg = SshConfig {
            host: String::new(),
            port: 0,
            user: String::new(),
            auth: SshAuth::Password(String::new()),
            jump: None,
            x11: false,
        };
        self.push_session(title, cfg, handle, Vec::new(), None, true, program);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_session(
        &mut self,
        title: String,
        config: SshConfig,
        handle: SshHandle,
        forwards: Vec<ForwardSpec>,
        tunnel: Option<TunnelHandle>,
        local: bool,
        program: String,
    ) {
        let (cols, rows) = (80u16, 24u16);
        let session = Session {
            title,
            handle,
            config,
            parser: vt100::Parser::new(rows, cols, self.scrollback),
            cols,
            rows,
            status: "连接中…".to_string(),
            connected: false,
            scrollback: 0,
            sel: None,
            shell_cwd: String::new(),
            osc_buf: Vec::new(),
            follow_last: String::new(),
            integ_injected: false,
            blocks: Vec::new(),
            block_view: false,
            focus_block: None,
            cmd_capture: None,
            capturing_output: false,
            input_line: String::new(),
            pw_input: String::new(),
            cmd_history: Vec::new(),
            hist_idx: None,
            comp_stem: None,
            comp_idx: 0,
            search_open: false,
            search_query: String::new(),
            search_last: String::new(),
            search_hits: Vec::new(),
            search_pos: 0,
            sftp: None,
            follow_cwd: false,
            cwd: "/".to_string(),
            entries: Vec::new(),
            sftp_status: String::new(),
            sftp_progress: None,
            sftp_show_hidden: false,
            sftp_sort: 0,
            sftp_chmod: None,
            sftp_edits: Vec::new(),
            new_dir: String::new(),
            renaming: None,
            tunnel,
            forwards,
            tunnel_ports: Vec::new(),
            tunnel_status: String::new(),
            log: None,
            log_path: String::new(),
            auto_reconnect: true,
            exited_clean: false,
            reconnect_at: None,
            reconnect_tries: 0,
            local,
            program,
            force_integ: false,
            on_connect: String::new(),
            on_connect_sent: false,
            trig_buf: String::new(),
            remote_cmds: Vec::new(),
            remote_cmds_loaded: false,
            dyn_cache: std::collections::HashMap::new(),
            dyn_pending: std::collections::HashSet::new(),
            images: Vec::new(),
            sixel_active: false,
            sixel_esc: false,
            sixel_buf: Vec::new(),
        };
        self.tabs.push(session);
        self.active = Some(self.tabs.len() - 1);
        self.form.error.clear();
    }

    pub(super) fn save_from_form(&mut self) {
        if self.form.host.trim().is_empty() || self.form.user.trim().is_empty() {
            self.form.error = "请填主机和用户名".to_string();
            return;
        }
        let name = if self.form.name.trim().is_empty() {
            format!("{}@{}", self.form.user.trim(), self.form.host.trim())
        } else {
            self.form.name.trim().to_string()
        };
        let (password_enc, passphrase_enc) = if self.form.save_secret {
            (
                ssh::encrypt_secret(&self.form.password),
                ssh::encrypt_secret(self.form.passphrase.trim()),
            )
        } else {
            (String::new(), String::new())
        };
        let (jump_password_enc, jump_passphrase_enc) = if self.form.save_secret {
            (
                ssh::encrypt_secret(&self.form.jump_password),
                ssh::encrypt_secret(self.form.jump_passphrase.trim()),
            )
        } else {
            (String::new(), String::new())
        };
        let jump_on = self.form.jump_enabled && !self.form.jump_host.trim().is_empty();
        let entry = SavedSession {
            name,
            host: self.form.host.trim().to_string(),
            port: self.form.port.trim().parse().unwrap_or(22),
            user: self.form.user.trim().to_string(),
            auth: self.form.auth,
            group: self.form.group.trim().to_string(),
            key_path: self.form.key_path.trim().to_string(),
            password_enc,
            passphrase_enc,
            jump_host: if jump_on { self.form.jump_host.trim().to_string() } else { String::new() },
            jump_port: self.form.jump_port.trim().parse().unwrap_or(22),
            jump_user: self.form.jump_user.trim().to_string(),
            jump_auth: self.form.jump_auth,
            jump_key_path: self.form.jump_key_path.trim().to_string(),
            jump_password_enc,
            jump_passphrase_enc,
            forwards: parse_forwards(&self.form.forwards_text),
            on_connect: self.form.on_connect.clone(),
            x11: self.form.x11,
        };
        // Replace an existing entry with the same name, else append.
        if let Some(slot) = self.saved.iter_mut().find(|s| s.name == entry.name) {
            *slot = entry;
        } else {
            self.saved.push(entry);
        }
        ssh::save_sessions(&self.saved);
        self.form.error = "已保存".to_string();
    }

    pub(super) fn connect_from_form(&mut self) {
        if self.form.host.trim().is_empty() || self.form.user.trim().is_empty() {
            self.form.error = "请填主机和用户名".to_string();
            return;
        }
        let auth = match self.form.auth {
            AuthKind::Password => SshAuth::Password(self.form.password.clone()),
            AuthKind::Key => {
                if self.form.key_path.trim().is_empty() {
                    self.form.error = "请选择私钥文件".to_string();
                    return;
                }
                let pass = self.form.passphrase.trim();
                SshAuth::Key {
                    path: std::path::PathBuf::from(self.form.key_path.trim()),
                    passphrase: if pass.is_empty() { None } else { Some(pass.to_string()) },
                }
            }
        };
        let cfg = SshConfig {
            host: self.form.host.trim().to_string(),
            port: self.form.port.trim().parse().unwrap_or(22),
            user: self.form.user.trim().to_string(),
            auth,
            jump: self.form_jump(),
            x11: self.form.x11,
        };
        let forwards = parse_forwards(&self.form.forwards_text);
        let title = if self.form.name.trim().is_empty() {
            format!("{}@{}", cfg.user, cfg.host)
        } else {
            self.form.name.trim().to_string()
        };
        self.open_tab(title, cfg, forwards);
        let oc = self.form.on_connect.clone();
        if let Some(last) = self.tabs.last_mut() {
            last.on_connect = oc;
        }
        self.form.password.clear();
    }

    /// Build the ProxyJump leg from the form (None if disabled / no host).
    pub(super) fn form_jump(&self) -> Option<Box<SshConfig>> {
        if !self.form.jump_enabled || self.form.jump_host.trim().is_empty() {
            return None;
        }
        let auth = match self.form.jump_auth {
            AuthKind::Password => SshAuth::Password(self.form.jump_password.clone()),
            AuthKind::Key => SshAuth::Key {
                path: std::path::PathBuf::from(self.form.jump_key_path.trim()),
                passphrase: {
                    let p = self.form.jump_passphrase.trim();
                    if p.is_empty() { None } else { Some(p.to_string()) }
                },
            },
        };
        Some(Box::new(SshConfig {
            host: self.form.jump_host.trim().to_string(),
            port: self.form.jump_port.trim().parse().unwrap_or(22),
            user: self.form.jump_user.trim().to_string(),
            auth,
            jump: None,
            x11: false,
        }))
    }

    /// Tear down tab `i`'s dead connection and dial a fresh one (same config).
    pub(super) fn do_reconnect(&mut self, i: usize) {
        let cfg = self.tabs[i].config.clone();
        let (cols, rows) = (self.tabs[i].cols.max(1), self.tabs[i].rows.max(1));
        let scrollback = self.scrollback;
        let s = &mut self.tabs[i];
        s.handle = if s.local {
            ssh::connect_local(s.program.clone(), cols, rows)
        } else {
            ssh::connect(cfg.clone(), cols, rows)
        };
        s.parser = vt100::Parser::new(rows, cols, scrollback);
        s.status = "连接中…".to_string();
        s.connected = false;
        s.exited_clean = false;
        s.on_connect_sent = false; // re-run the login script on the new connection
        s.remote_cmds_loaded = false;
        s.remote_cmds.clear();
        s.dyn_cache.clear();
        s.dyn_pending.clear();
        s.scrollback = 0;
        s.sel = None;
        s.shell_cwd.clear();
        s.osc_buf.clear();
        s.follow_last.clear();
        s.integ_injected = false;
        s.blocks.clear();
        s.cmd_capture = None;
        s.capturing_output = false;
        s.search_open = false;
        s.search_hits.clear();
        s.sftp = None; // the old SFTP connection died with the session
        // Restart tunnels on the fresh connection.
        s.tunnel = if s.forwards.is_empty() {
            None
        } else {
            Some(ssh::tunnel_connect(cfg, s.forwards.clone()))
        };
        s.tunnel_ports.clear();
        s.tunnel_status.clear();
    }

}
