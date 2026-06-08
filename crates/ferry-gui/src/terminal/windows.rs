//! Modal windows/dialogs: keyboard-interactive auth, snippets, notebook, search, settings.
use super::*;

impl TerminalManager {
    /// Confirmation modal shown before running a destructive command.
    pub(super) fn danger_dialog(&mut self, ui: &mut egui::Ui) {
        let Some((tab, cmd, reason)) = self.danger_confirm.clone() else {
            return;
        };
        let mut run = false;
        let mut cancel = false;
        egui::Window::new("⚠️ 危险命令确认")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ui.ctx(), |ui| {
                ui.label(
                    egui::RichText::new(format!("检测到：{reason}"))
                        .color(Color32::from_rgb(220, 120, 60))
                        .strong(),
                );
                ui.add_space(4.0);
                ui.label("即将执行：");
                ui.add(
                    egui::Label::new(egui::RichText::new(&cmd).monospace())
                        .wrap(),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .button(egui::RichText::new("⚠ 仍然执行").color(Color32::from_rgb(220, 120, 60)))
                        .clicked()
                    {
                        run = true;
                    }
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                });
                ui.label(
                    egui::RichText::new("Enter 取消 · 仅块视图输入栏会拦截")
                        .size(10.5)
                        .color(Color32::GRAY),
                );
            });
        // Enter / Esc both cancel (the safe default).
        if ui.input(|i| i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::Enter)) {
            cancel = true;
        }
        if run {
            self.danger_confirm = None;
            if tab < self.tabs.len() {
                self.run_command(tab, cmd);
            }
        } else if cancel {
            // Put the command back in the input bar so the user can edit it.
            if tab < self.tabs.len() {
                self.tabs[tab].input_line = cmd;
            }
            self.danger_confirm = None;
        }
    }

    /// Modal for a keyboard-interactive challenge (2FA code, PAM prompt, …).
    pub(super) fn auth_dialog(&mut self, ui: &mut egui::Ui) {
        if self.auth_prompt.is_none() {
            return;
        }
        let mut submit = false;
        let mut cancel = false;
        {
            let ap = self.auth_prompt.as_mut().unwrap();
            egui::Window::new("🔐 需要验证")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ui.ctx(), |ui| {
                    if !ap.instruction.trim().is_empty() {
                        ui.label(&ap.instruction);
                        ui.add_space(4.0);
                    }
                    let mut first = true;
                    for (label, echo, answer) in ap.fields.iter_mut() {
                        ui.label(label.as_str());
                        let mut te = egui::TextEdit::singleline(answer).desired_width(280.0);
                        if !*echo {
                            te = te.password(true);
                        }
                        let r = ui.add(te);
                        if first {
                            r.request_focus();
                            first = false;
                        }
                        ui.add_space(4.0);
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        submit = true;
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("确定").clicked() {
                            submit = true;
                        }
                        if ui.button("取消").clicked() {
                            cancel = true;
                        }
                    });
                });
        }
        if submit {
            let (tab, answers) = {
                let ap = self.auth_prompt.as_ref().unwrap();
                (
                    ap.tab,
                    ap.fields.iter().map(|(_, _, a)| a.clone()).collect::<Vec<_>>(),
                )
            };
            if let Some(s) = self.tabs.get(tab) {
                s.handle.send_auth(answers);
            }
            self.auth_prompt = None;
        } else if cancel {
            self.auth_prompt = None;
        }
    }

    pub(super) fn persist_triggers(&mut self) {
        self.trig_re = compile_triggers(&self.triggers);
        ssh::save_triggers(&self.triggers);
    }

    /// Window to fill `{{param}}` values for a parameterized snippet, then send.
    pub(super) fn snip_fill_window(&mut self, ui: &mut egui::Ui) {
        if self.snip_fill.is_none() {
            return;
        }
        let mut run = false;
        let mut cancel = false;
        let mut win_open = true;
        egui::Window::new("填写参数")
            .open(&mut win_open)
            .collapsible(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ui.ctx(), |ui| {
                let (_, tmpl, params) = self.snip_fill.as_mut().unwrap();
                ui.label(egui::RichText::new(tmpl.as_str()).monospace().color(Color32::GRAY));
                ui.separator();
                for (name, val) in params.iter_mut() {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(name.as_str()).strong());
                        ui.text_edit_singleline(val);
                    });
                }
                if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    run = true;
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("▶ 执行").clicked() {
                        run = true;
                    }
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                });
            });
        if run {
            if let Some((tab, tmpl, params)) = self.snip_fill.take() {
                let cmd = substitute_params(&tmpl, &params);
                if let Some(s) = self.tabs.get(tab) {
                    let mut b = cmd.into_bytes();
                    b.push(b'\n');
                    s.handle.send_input(b);
                }
                if let Some(s) = self.tabs.get_mut(tab) {
                    s.scrollback = 0;
                }
            }
        } else if cancel || !win_open {
            self.snip_fill = None;
        }
    }

    /// Send a command to the active terminal tab (used by notebooks/snippets).
    pub(super) fn send_to_active(&mut self, cmd: &str) {
        if let Some(active) = self.active {
            if active < self.tabs.len() {
                let mut b = cmd.as_bytes().to_vec();
                b.push(b'\n');
                self.tabs[active].handle.send_input(b);
                self.tabs[active].scrollback = 0;
            }
        }
    }

    /// Runnable-markdown notebook window: `$ cmd` lines and ``` code blocks get a
    /// ▶ button that sends the command to the active terminal tab.
    pub(super) fn notebook_window(&mut self, ui: &mut egui::Ui) {
        if !self.notebook_open {
            return;
        }
        if !self.notebook_loaded {
            self.notebook_text = ssh::load_notebook();
            self.notebook_loaded = true;
        }
        let mut open = true;
        let mut to_send: Option<String> = None;
        let mut save = false;
        let edit = self.notebook_edit;
        egui::Window::new("📓 笔记本")
            .open(&mut open)
            .default_size([520.0, 460.0])
            .show(ui.ctx(), |ui| {
                ui.horizontal(|ui| {
                    if ui.selectable_label(!edit, "▶ 运行").clicked() {
                        self.notebook_edit = false;
                    }
                    if ui.selectable_label(edit, "✏ 编辑").clicked() {
                        self.notebook_edit = true;
                    }
                    ui.separator();
                    if ui.button("💾 保存").clicked() {
                        save = true;
                    }
                    if self.active.is_none() {
                        ui.label(egui::RichText::new("（无活动标签）").color(Color32::GRAY));
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.notebook_edit {
                            ui.add(
                                egui::TextEdit::multiline(&mut self.notebook_text)
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(22)
                                    .font(egui::TextStyle::Monospace),
                            );
                        } else {
                            let text = self.notebook_text.clone();
                            render_notebook(ui, &text, &mut to_send);
                        }
                    });
            });
        if save {
            ssh::save_notebook(&self.notebook_text);
        }
        if let Some(cmd) = to_send {
            self.send_to_active(&cmd);
        }
        if !open {
            // Auto-save on close so edits aren't lost.
            ssh::save_notebook(&self.notebook_text);
            self.notebook_open = false;
        }
    }

    /// Global history search: matches commands across every tab's input history
    /// and command blocks; results can be re-run on their tab or copied.
    pub(super) fn hist_search_window(&mut self, ui: &mut egui::Ui) {
        if !self.hist_search_open {
            return;
        }
        let mut open = true;
        let mut run: Option<(usize, String)> = None;
        let mut copy: Option<String> = None;
        // Gather (tab, command) pairs once, newest first, deduped per tab+command.
        let q = self.hist_search_query.to_lowercase();
        let mut results: Vec<(usize, String, String)> = Vec::new(); // (tab, title, command)
        if !q.is_empty() {
            let mut seen: std::collections::HashSet<(usize, String)> = std::collections::HashSet::new();
            for (ti, tab) in self.tabs.iter().enumerate() {
                // Block commands first (actually executed), then input history.
                let cmds = tab
                    .blocks
                    .iter()
                    .map(|b| b.command.clone())
                    .chain(tab.cmd_history.iter().cloned());
                for c in cmds {
                    let c = c.trim().to_string();
                    if c.is_empty() || !c.to_lowercase().contains(&q) {
                        continue;
                    }
                    if seen.insert((ti, c.clone())) {
                        results.push((ti, tab.title.clone(), c));
                    }
                }
            }
            // Newest tabs/commands roughly last-added → show most recent first.
            results.reverse();
        }
        egui::Window::new("🔎 全局历史搜索")
            .open(&mut open)
            .default_size([560.0, 420.0])
            .show(ui.ctx(), |ui| {
                ui.horizontal(|ui| {
                    ui.label("🔍");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.hist_search_query)
                            .hint_text("搜索所有标签的命令历史…")
                            .desired_width(360.0),
                    )
                    .request_focus();
                });
                ui.separator();
                if self.hist_search_query.is_empty() {
                    ui.label(egui::RichText::new("输入关键字搜索全部标签的命令").color(Color32::GRAY));
                    return;
                }
                ui.label(
                    egui::RichText::new(format!("{} 条匹配", results.len()))
                        .color(Color32::GRAY)
                        .size(11.5),
                );
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (idx, (ti, title, cmd)) in results.iter().enumerate().take(300) {
                            ui.push_id(idx, |ui| {
                                ui.horizontal(|ui| {
                                    if ui.button("▶").on_hover_text("在该标签运行").clicked() {
                                        run = Some((*ti, cmd.clone()));
                                    }
                                    if ui.button("📋").on_hover_text("复制命令").clicked() {
                                        copy = Some(cmd.clone());
                                    }
                                    ui.label(
                                        egui::RichText::new(format!("[{title}]"))
                                            .color(Color32::GRAY)
                                            .size(11.0),
                                    );
                                    ui.label(egui::RichText::new(cmd).monospace());
                                });
                            });
                        }
                    });
            });
        if let Some((ti, cmd)) = run {
            if ti < self.tabs.len() {
                let mut b = cmd.into_bytes();
                b.push(b'\n');
                self.tabs[ti].handle.send_input(b);
                self.tabs[ti].scrollback = 0;
                self.active = Some(ti);
            }
        }
        if let Some(c) = copy {
            ui.ctx().copy_text(c);
        }
        if !open {
            self.hist_search_open = false;
        }
    }

    /// Terminal settings window (theme / font / scrollback / triggers / keys).
    pub(super) fn settings_window(&mut self, ui: &mut egui::Ui) {
        if !self.settings_open {
            return;
        }
        let mut win_open = true;
        let mut theme = self.theme;
        let mut font = self.font_size;
        let mut sb = self.scrollback;
        let mut pref_changed = false;
        let mut del_trig: Option<usize> = None;
        let mut add_trig = false;
        let mut trig_toggled = false;
        let mut remove_host: Option<String> = None;
        egui::Window::new("⚙ 终端设置")
            .open(&mut win_open)
            .default_width(480.0)
            .resizable(true)
            .show(ui.ctx(), |ui| {
                egui::Grid::new("settings_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("主题");
                        egui::ComboBox::from_id_salt("set_theme")
                            .selected_text(THEMES[theme.min(THEMES.len() - 1)].name)
                            .show_ui(ui, |ui| {
                                for (i, t) in THEMES.iter().enumerate() {
                                    if ui.selectable_value(&mut theme, i, t.name).clicked() {
                                        pref_changed = true;
                                    }
                                }
                            });
                        ui.end_row();
                        ui.label("字号");
                        if ui.add(egui::Slider::new(&mut font, 8.0..=30.0)).changed() {
                            pref_changed = true;
                        }
                        ui.end_row();
                        ui.label("回看行数");
                        if ui
                            .add(egui::Slider::new(&mut sb, 500..=100_000).logarithmic(true))
                            .changed()
                        {
                            pref_changed = true;
                        }
                        ui.end_row();
                        ui.label("广播输入");
                        ui.checkbox(&mut self.broadcast, "发送到所有已连接标签 (MultiExec)");
                        ui.end_row();
                    });
                ui.label(
                    egui::RichText::new("回看行数对新开 / 重连的标签生效")
                        .size(11.0)
                        .color(Color32::GRAY),
                );
                ui.separator();
                ui.label(egui::RichText::new("快捷键").strong());
                ui.label(
                    egui::RichText::new(
                        "Ctrl+Shift+P 命令面板 · Ctrl+Shift+F 搜索 · Ctrl+Shift+A AI · Ctrl +/-/0 字号 · Ctrl+点击 打开链接 · 选中即复制 · 右键标签 重命名/克隆/移动",
                    )
                    .size(11.5)
                    .color(Color32::GRAY),
                );
                ui.separator();
                ui.label(egui::RichText::new("输出触发器（正则匹配输出）").strong());
                for (i, t) in self.triggers.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        if ui.small_button("🗑").clicked() {
                            del_trig = Some(i);
                        }
                        if ui.checkbox(&mut t.enabled, "").changed() {
                            trig_toggled = true;
                        }
                        ui.label(egui::RichText::new(&t.pattern).monospace());
                        let mut tags = Vec::new();
                        if t.color.is_some() {
                            tags.push("高亮");
                        }
                        if !t.send.is_empty() {
                            tags.push("自动应答");
                        }
                        if t.notify {
                            tags.push("提醒");
                        }
                        ui.label(
                            egui::RichText::new(tags.join(" / "))
                                .size(11.0)
                                .color(Color32::GRAY),
                        );
                    });
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("正则");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.trig_pattern)
                            .desired_width(200.0)
                            .hint_text("如  error|failed|\\bWARN\\b"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.trig_highlight, "高亮");
                    ui.color_edit_button_rgb(&mut self.trig_color);
                    ui.checkbox(&mut self.trig_notify, "提醒");
                });
                ui.horizontal(|ui| {
                    ui.label("自动应答");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.trig_send)
                            .desired_width(200.0)
                            .hint_text("匹配后自动发送的文本(可空，会自动加回车)"),
                    );
                });
                if ui.button("➕ 添加触发器").clicked() {
                    add_trig = true;
                }
                ui.separator();
                egui::CollapsingHeader::new("🔑 已知主机 (known_hosts)").show(ui, |ui| {
                    let hosts = ssh::list_known_hosts();
                    if hosts.is_empty() {
                        ui.label(egui::RichText::new("（暂无记录）").color(Color32::GRAY));
                    }
                    for (host, fp) in &hosts {
                        ui.horizontal(|ui| {
                            if ui
                                .small_button("🗑")
                                .on_hover_text("删除此主机密钥记录")
                                .clicked()
                            {
                                remove_host = Some(host.clone());
                            }
                            ui.label(egui::RichText::new(host).monospace().strong());
                        });
                        ui.label(
                            egui::RichText::new(fp)
                                .monospace()
                                .size(10.5)
                                .color(Color32::GRAY),
                        );
                    }
                    ui.label(
                        egui::RichText::new("删除后下次连接将重新记录该主机指纹 (TOFU)。")
                            .size(11.0)
                            .color(Color32::GRAY),
                    );
                });
            });

        if let Some(h) = remove_host {
            ssh::remove_known_host(&h);
        }
        if pref_changed {
            self.theme = theme;
            self.font_size = font;
            self.scrollback = sb;
            ssh::save_prefs(self.theme, self.font_size, self.scrollback);
        }
        if let Some(i) = del_trig {
            self.triggers.remove(i);
            self.persist_triggers();
        }
        if add_trig && !self.trig_pattern.trim().is_empty() {
            let color = if self.trig_highlight {
                Some([
                    (self.trig_color[0] * 255.0) as u8,
                    (self.trig_color[1] * 255.0) as u8,
                    (self.trig_color[2] * 255.0) as u8,
                ])
            } else {
                None
            };
            self.triggers.push(Trigger {
                pattern: self.trig_pattern.trim().to_string(),
                color,
                send: self.trig_send.clone(),
                notify: self.trig_notify,
                enabled: true,
            });
            self.trig_pattern.clear();
            self.trig_send.clear();
            self.persist_triggers();
        }
        if trig_toggled {
            self.persist_triggers();
        }
        if !win_open {
            self.settings_open = false;
        }
    }

}
