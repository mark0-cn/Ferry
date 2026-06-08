//! command-block view + dynamic completion queries + block input bar.
use super::*;

impl TerminalManager {
    /// Bottom dock: command-block cards (status stripe, header, output).
    pub(super) fn blocks_panel(&mut self, ui: &mut egui::Ui, i: usize) {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("命令块").strong());
            ui.label(
                egui::RichText::new(format!("{}", self.tabs[i].blocks.len()))
                    .color(Color32::GRAY),
            );
            if ui.small_button("清空").clicked() {
                self.tabs[i].blocks.clear();
            }
            ui.checkbox(&mut self.blocks_fav_only, "🔖 只看收藏");
        });
        // Adapt the remote pty width to the panel so command output wraps to fit
        // (block view never renders the grid, so terminal_view's resize never runs).
        let cw = ui
            .ctx()
            .fonts_mut(|f| f.glyph_width(&egui::FontId::monospace(13.0), 'M').max(1.0));
        let cols = (((ui.available_width() - 60.0) / cw).floor() as u16).clamp(20, 400);
        {
            let s = &mut self.tabs[i];
            let rows = 40u16;
            if (cols, rows) != (s.cols, s.rows) {
                s.cols = cols;
                s.rows = rows;
                s.parser.screen_mut().set_size(rows, cols);
                s.handle.resize(cols, rows);
            }
        }
        if self.tabs[i].blocks.is_empty() {
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new("在终端里执行命令即可（首次会自动注入 shell 集成）。")
                    .size(12.0)
                    .color(Color32::GRAY),
            );
            return;
        }

        // Ctrl+↑/↓ jumps between command blocks (prompts).
        let nblocks = self.tabs[i].blocks.len();
        let (jump_prev, jump_next) = ui.input_mut(|inp| {
            (
                inp.consume_key(egui::Modifiers::CTRL, egui::Key::ArrowUp),
                inp.consume_key(egui::Modifiers::CTRL, egui::Key::ArrowDown),
            )
        });
        if jump_prev || jump_next {
            let cur = self.tabs[i].focus_block.unwrap_or(nblocks.saturating_sub(1));
            let next = if jump_prev {
                cur.saturating_sub(1)
            } else {
                (cur + 1).min(nblocks - 1)
            };
            self.tabs[i].focus_block = Some(next);
        }
        let focus = self.tabs[i].focus_block;
        let scroll_to_focus = jump_prev || jump_next;

        let theme = &THEMES[self.theme.min(THEMES.len() - 1)];
        let (term_bg, term_fg) = (theme.bg, theme.fg);

        let mut rerun: Option<String> = None;
        let mut copy_text: Option<String> = None;
        let mut save_snip: Option<String> = None;
        let mut toggle: Option<usize> = None;
        let mut bookmark: Option<usize> = None;
        let mut fix: Option<String> = None;
        let fav_only = self.blocks_fav_only;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for (bi, b) in self.tabs[i].blocks.iter().enumerate() {
                    if fav_only && !b.bookmarked {
                        continue;
                    }
                    // Hide internal hidden completion-query blocks.
                    if b.command.contains("#FERRYCMDS") || b.command.contains("#FERRYGEN") {
                        continue;
                    }
                    let status = if b.running {
                        Color32::from_rgb(230, 190, 60)
                    } else if b.exit == Some(0) {
                        Color32::from_rgb(90, 200, 120)
                    } else {
                        Color32::from_rgb(220, 90, 90)
                    };
                    let failed = !b.running && b.exit.unwrap_or(0) != 0;
                    let resp = egui::Frame::group(ui.style())
                        .inner_margin(egui::Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let caret = if b.collapsed { "▶" } else { "▼" };
                                if ui.small_button(caret).clicked() {
                                    toggle = Some(bi);
                                }
                                ui.label(egui::RichText::new("●").color(status).monospace());
                                let cmd = if b.command.is_empty() {
                                    "(空命令)".to_string()
                                } else {
                                    b.command.clone()
                                };
                                ui.label(
                                    egui::RichText::new(cmd)
                                        .monospace()
                                        .strong()
                                        .color(ui.visuals().strong_text_color()),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if failed
                                            && ui
                                                .small_button("🔧 修复")
                                                .on_hover_text("用 AI 诊断 / 给出修复命令")
                                                .clicked()
                                        {
                                            fix = Some(format!(
                                                "command: {}\nexit: {}\noutput:\n{}",
                                                b.command,
                                                b.exit.unwrap_or(-1),
                                                tail_chars(&render_output(&b.output), 3000)
                                            ));
                                        }
                                        let star = if b.bookmarked { "🔖" } else { "☆" };
                                        if ui.small_button(star).on_hover_text("收藏").clicked() {
                                            bookmark = Some(bi);
                                        }
                                        if ui.small_button("重跑").clicked() {
                                            rerun = Some(b.command.clone());
                                        }
                                        if ui.small_button("存").on_hover_text("存为片段").clicked() {
                                            save_snip = Some(b.command.clone());
                                        }
                                        if ui
                                            .small_button("md")
                                            .on_hover_text("复制为 Markdown")
                                            .clicked()
                                        {
                                            copy_text = Some(format!(
                                                "$ {}\n```\n{}\n```",
                                                b.command,
                                                render_output(&b.output)
                                            ));
                                        }
                                        if ui.small_button("复制输出").clicked() {
                                            copy_text = Some(b.output.clone());
                                        }
                                        if ui.small_button("复制命令").clicked() {
                                            copy_text = Some(b.command.clone());
                                        }
                                        // status badge + duration
                                        let badge = if b.running {
                                            "运行中".to_string()
                                        } else if b.exit == Some(0) {
                                            "成功".to_string()
                                        } else {
                                            format!("退出 {}", b.exit.unwrap_or(-1))
                                        };
                                        ui.label(egui::RichText::new(badge).color(status).size(12.0));
                                        if let Some(ms) = b.dur_ms {
                                            ui.label(
                                                egui::RichText::new(fmt_dur(ms))
                                                    .color(Color32::GRAY)
                                                    .size(11.5),
                                            );
                                        }
                                    },
                                );
                            });
                            let out = b.output.trim_end();
                            if !b.collapsed && !out.is_empty() {
                                ui.add_space(3.0);
                                egui::Frame::new()
                                    .fill(term_bg)
                                    .corner_radius(4.0)
                                    .inner_margin(egui::Margin::symmetric(8, 5))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        let shown = tail_chars(&render_output(&b.raw), 8000);
                                        let job = sgr_to_job(&shown, term_fg, theme, 12.5);
                                        ui.add(egui::Label::new(job).selectable(true));
                                    });
                            }
                        })
                        .response;
                    // left status stripe.
                    let stripe = egui::Rect::from_min_max(
                        resp.rect.min,
                        egui::pos2(resp.rect.min.x + 3.0, resp.rect.max.y),
                    );
                    ui.painter().rect_filled(stripe, 0.0, status);
                    // Highlight + scroll to the Ctrl+↑/↓ focused block.
                    if focus == Some(bi) {
                        ui.painter().rect_stroke(
                            resp.rect,
                            6.0,
                            egui::Stroke::new(1.5, Color32::from_rgb(90, 140, 230)),
                            egui::StrokeKind::Inside,
                        );
                        if scroll_to_focus {
                            resp.scroll_to_me(Some(egui::Align::Center));
                        }
                    }
                    ui.add_space(6.0);
                }
            });

        if let Some(bi) = toggle {
            if let Some(b) = self.tabs[i].blocks.get_mut(bi) {
                b.collapsed = !b.collapsed;
            }
        }
        if let Some(bi) = bookmark {
            if let Some(b) = self.tabs[i].blocks.get_mut(bi) {
                b.bookmarked = !b.bookmarked;
            }
        }
        if let Some(prompt) = fix {
            self.ai_open = true;
            self.start_ai(ai::SYS_FIX.to_string(), prompt, true);
        }
        if let Some(t) = copy_text {
            if !t.is_empty() {
                ui.ctx().copy_text(t);
            }
        }
        if let Some(cmd) = rerun {
            if !cmd.is_empty() {
                self.dispatch_command(i, cmd);
            }
        }
        if let Some(cmd) = save_snip {
            let cmd = cmd.trim().to_string();
            if !cmd.is_empty() && !self.snippets.iter().any(|s| s.command == cmd) {
                let name: String = cmd.chars().take(40).collect();
                self.snippets.push(Snippet { name, command: cmd });
                ssh::save_snippets(&self.snippets);
            }
        }
    }

    /// command input bar (block view, non-TUI). Enter sends; ↑/↓ history.
    /// Discover the remote host's commands ($PATH executables) once per
    /// connection so Tab completion knows them. Runs a hidden enumeration
    /// command via the block system and captures+removes its block.
    pub(super) fn ensure_remote_cmds(&mut self, i: usize) {
        let s = &mut self.tabs[i];
        // Capture finished hidden completion blocks (#FERRYCMDS = $PATH names,
        // #FERRYGEN <key> = a dynamic generator result), parse them, then drop them.
        loop {
            let Some(idx) = s.blocks.iter().position(|b| {
                !b.running && (b.command.contains("#FERRYCMDS") || b.command.contains("#FERRYGEN"))
            }) else {
                break;
            };
            let b = s.blocks.remove(idx);
            if b.command.contains("#FERRYCMDS") {
                let mut set = std::collections::BTreeSet::new();
                for tok in b.output.split_whitespace() {
                    if tok.len() <= 64
                        && !tok.is_empty()
                        && tok.bytes().all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'+')
                        })
                    {
                        set.insert(tok.to_string());
                    }
                }
                s.remote_cmds = set.into_iter().take(6000).collect();
            } else if let Some(rest) = b.command.split("#FERRYGEN").nth(1) {
                let key = rest.trim().to_string();
                let items: Vec<String> = b
                    .output
                    .split('\n')
                    .map(|l| l.trim_end_matches('\r').trim().to_string())
                    .filter(|l| !l.is_empty() && l != "./" && l != "../" && !l.contains(' '))
                    .take(2000)
                    .collect();
                s.dyn_pending.remove(&key);
                s.dyn_cache.insert(key, items);
            }
        }
        // Kick off $PATH enumeration once shell integration (OSC 133) is active.
        if !s.remote_cmds_loaded && s.connected && !s.local && s.integ_injected {
            s.remote_cmds_loaded = true;
            // Portable across bash/zsh/sh (avoids unquoted-$PATH word-splitting quirks).
            let cmd =
                b"echo \"$PATH\"|tr ':' '\\n'|while read -r d;do ls \"$d\" 2>/dev/null;done #FERRYCMDS\n";
            s.handle.send_input(cmd.to_vec());
        }
    }

    /// Fire a hidden dynamic-completion query (path listing, git branches, …) for
    /// `key` if it isn't cached or already in flight. The result is captured by
    /// `ensure_remote_cmds` from the resulting (hidden) OSC133 block.
    pub(super) fn fire_dyn_query(&mut self, i: usize, key: &str, cmd: &str) {
        let s = &mut self.tabs[i];
        if !s.connected || s.local || !s.integ_injected {
            return;
        }
        if s.dyn_cache.contains_key(key) || s.dyn_pending.contains(key) || s.dyn_pending.len() > 4 {
            return;
        }
        s.dyn_pending.insert(key.to_string());
        s.handle
            .send_input(format!("{cmd} #FERRYGEN {key}\n").into_bytes());
    }

    pub(super) fn block_input_bar(&mut self, ui: &mut egui::Ui, i: usize) {
        ui.add_space(3.0);
        // When a modal window (AI / settings / …) is open, don't grab the keyboard.
        let modal = self.modal_open();
        self.ensure_remote_cmds(i);

        // Interactive password prompt (sudo / ssh key / su / mysql -p): swap the
        // command bar for a masked field. Input goes STRAIGHT to the PTY — not
        // echoed, not stored in history, not run through the command guard.
        let pw_prompt = self.tabs[i]
            .blocks
            .last()
            .filter(|b| b.running)
            .and_then(|b| safety::password_prompt(&b.output));
        if let Some(prompt) = pw_prompt {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("🔒").size(14.0));
                ui.label(
                    egui::RichText::new(prompt.trim())
                        .monospace()
                        .color(Color32::from_rgb(210, 180, 90)),
                );
            });
            let mut do_send = false;
            ui.horizontal(|ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.tabs[i].pw_input)
                        .password(true)
                        .desired_width((ui.available_width() - 150.0).max(120.0))
                        .hint_text("输入密码 · 隐藏且不记录 · Enter 发送"),
                );
                if !modal && ui.memory(|m| m.focused().is_none()) {
                    resp.request_focus();
                }
                if resp.lost_focus() && ui.input(|inp| inp.key_pressed(egui::Key::Enter)) {
                    do_send = true;
                }
                if ui.button("发送").clicked() {
                    do_send = true;
                }
                if ui.button("Ctrl-C").on_hover_text("取消当前命令").clicked() {
                    self.tabs[i].handle.send_input(vec![0x03]);
                    self.tabs[i].pw_input.clear();
                }
            });
            ui.label(
                egui::RichText::new("⚠ 检测到密码提示：输入直接发往远端，不回显、不进历史")
                    .size(10.5)
                    .color(Color32::GRAY),
            );
            if do_send {
                let pw = std::mem::take(&mut self.tabs[i].pw_input);
                let mut bytes = pw.into_bytes();
                bytes.push(b'\r'); // CR = Enter (matches the terminal-view convention)
                self.tabs[i].handle.send_input(bytes);
                self.tabs[i].scrollback = 0;
            }
            return;
        }

        let mut send = false;
        let mut interrupt = false;
        let mut hist_up = false;
        let mut hist_down = false;
        let mut tab_complete = false;
        let mut tab_back = false;
        let mut accept_completion = false;
        let mut pick: Option<String> = None;

        // Completion candidates from the typed "stem" (frozen while Tab-cycling).
        let stem = self.tabs[i]
            .comp_stem
            .clone()
            .unwrap_or_else(|| self.tabs[i].input_line.clone());
        // Suggestion history = input-bar history + commands actually run (blocks),
        // oldest→newest so completions() (which scans reversed) prefers recent ones.
        let hist: Vec<String> = {
            let s = &self.tabs[i];
            let mut h: Vec<String> = s
                .blocks
                .iter()
                .map(|b| b.command.clone())
                .filter(|c| !c.is_empty() && !c.contains("#FERRYCMDS") && !c.contains("#FERRYGEN"))
                .collect();
            h.extend(s.cmd_history.iter().cloned());
            h
        };
        let static_cands = completions(&stem, &hist, &self.tabs[i].remote_cmds);
        // dynamic completions (remote paths / git branches / …).
        let cwd = self.tabs[i].shell_cwd.clone();
        let (dyn_cands, dyn_req) = dynamic_completions(&stem, &self.tabs[i].dyn_cache, &cwd);
        if let Some((key, cmd)) = dyn_req {
            self.fire_dyn_query(i, &key, &cmd);
        }
        // Dynamic (more specific) first, then static; dedup; cap.
        let candidates = {
            let mut c = dyn_cands;
            for x in static_cands {
                if !c.contains(&x) {
                    c.push(x);
                }
            }
            c.truncate(40);
            c
        };

        let theme_fg = THEMES[self.theme.min(THEMES.len() - 1)].fg;
        let fsz = self.font_size.clamp(8.0, 30.0);
        let editor_id = egui::Id::new(("block_input", i));
        // Handle keys BEFORE the multiline editor so it never swallows Enter/Tab/↑↓.
        let editor_focused = ui.memory(|m| m.has_focus(editor_id));
        let single_line = !self.tabs[i].input_line.contains('\n');
        // True when the user has Tab-selected a candidate (menu is "engaged").
        let cycling_active = self.tabs[i].comp_stem.is_some();
        let has_sugg = self.active_ai
            && self.ai_sugg_tab == Some(i)
            && self.ai_sugg.is_some()
            && self.tabs[i].input_line.is_empty();
        let mut take_sugg = false;
        if editor_focused && !modal {
            ui.input_mut(|inp| {
                // Enter (no Shift): while a completion is selected, accept it and
                // close the menu; otherwise send. Shift+Enter falls through → newline.
                if inp.consume_key(egui::Modifiers::NONE, egui::Key::Enter) {
                    if cycling_active {
                        accept_completion = true;
                    } else {
                        send = true;
                    }
                }
                // Tab confirms the highlighted (or first) candidate; ↑/↓ navigate.
                if !candidates.is_empty()
                    && inp.consume_key(egui::Modifiers::NONE, egui::Key::Tab)
                {
                    accept_completion = true;
                } else if has_sugg && inp.consume_key(egui::Modifiers::NONE, egui::Key::Tab) {
                    // Empty input + an Active-AI suggestion: Tab accepts it.
                    take_sugg = true;
                }
                // ↑/↓ navigate the completion menu when it's open, else browse
                // history (single line only; Ctrl+↑/↓ = jump between blocks).
                if single_line {
                    let up = inp.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp);
                    let down = inp.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown);
                    if !candidates.is_empty() {
                        if up {
                            tab_back = true;
                        }
                        if down {
                            tab_complete = true;
                        }
                    } else {
                        if up {
                            hist_up = true;
                        }
                        if down {
                            hist_down = true;
                        }
                    }
                }
            });
        }
        // While navigating the menu, preview the highlighted candidate's tail as
        // gray ghost text after what was typed (committed to solid on confirm).
        let ghost: Option<String> = {
            let s = &self.tabs[i];
            if s.comp_stem.is_some() && !candidates.is_empty() {
                let active = s.comp_idx.min(candidates.len() - 1);
                candidates
                    .get(active)
                    .and_then(|c| c.strip_prefix(s.input_line.as_str()))
                    .filter(|g| !g.is_empty())
                    .map(|g| g.to_string())
            } else {
                None
            }
        };
        // Active-AI: dim "next command" suggestion chip when the input is empty.
        // Accept by clicking or pressing Tab (no completions are active when empty).
        let mut accept_sugg: Option<String> = None;
        if self.active_ai && self.ai_sugg_tab == Some(i) && self.tabs[i].input_line.is_empty() {
            if let Some(sugg) = self.ai_sugg.clone() {
                if take_sugg {
                    accept_sugg = Some(sugg.clone());
                }
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("💡 建议").color(Color32::GRAY).size(11.0));
                    if ui
                        .add(egui::Button::new(
                            egui::RichText::new(&sugg).monospace().size(fsz - 1.0),
                        ))
                        .on_hover_text("点此或按 Tab 接受")
                        .clicked()
                    {
                        accept_sugg = Some(sugg.clone());
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("✕").on_hover_text("忽略建议").clicked() {
                            self.ai_sugg = None;
                        }
                    });
                });
            }
        }
        if let Some(c) = accept_sugg {
            self.tabs[i].input_line = c;
            self.ai_sugg = None;
        }
        // Completion menu (Tab/Shift+Tab or ↑/↓ cycle, click to pick). Scrolls so
        // the highlighted candidate stays visible while cycling.
        if !candidates.is_empty() && !self.tabs[i].input_line.is_empty() {
            let cycling = self.tabs[i].comp_stem.is_some();
            let active = self.tabs[i].comp_idx.min(candidates.len().saturating_sub(1));
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                egui::ScrollArea::vertical()
                    .max_height(184.0)
                    .auto_shrink([true, true])
                    .show(ui, |ui| {
                        for (ci, cand) in candidates.iter().enumerate() {
                            let sel = cycling && ci == active;
                            let mut txt = egui::RichText::new(cand).monospace();
                            if sel {
                                txt =
                                    txt.strong().background_color(ui.visuals().selection.bg_fill);
                            }
                            // Row: candidate on the left, a dim spec description on the right.
                            let resp = ui
                                .horizontal(|ui| {
                                    // Plain clickable label (NOT selectable_label) so it
                                    // stays out of the Tab focus order.
                                    let r = ui
                                        .add(egui::Label::new(txt).sense(egui::Sense::click()));
                                    if let Some(d) = spec::describe(cand) {
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    egui::RichText::new(d)
                                                        .color(Color32::GRAY)
                                                        .size(11.0),
                                                );
                                            },
                                        );
                                    }
                                    r
                                })
                                .inner;
                            if sel {
                                resp.scroll_to_me(Some(egui::Align::Center));
                            }
                            if resp.clicked() {
                                pick = Some(cand.clone());
                            }
                        }
                    });
                ui.label(
                    egui::RichText::new("↑↓ 选择 · Tab/回车 确认 · 点击选用")
                        .color(Color32::GRAY)
                        .size(10.5),
                );
            });
        }
        ui.horizontal_top(|ui| {
            ui.label(
                egui::RichText::new(">")
                    .color(Color32::from_rgb(90, 200, 120))
                    .strong()
                    .monospace(),
            );
            let w = (ui.available_width() - 150.0).max(120.0);
            // Syntax-highlighting layouter (command / flags / strings / brackets),
            // plus an optional gray ghost suffix for the highlighted candidate.
            let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap: f32| {
                let mut job = highlight_cmd(buf.as_str(), fsz, theme_fg);
                if let Some(g) = &ghost {
                    job.append(
                        g,
                        0.0,
                        egui::text::TextFormat {
                            font_id: egui::FontId::monospace(fsz),
                            color: Color32::from_gray(120),
                            ..Default::default()
                        },
                    );
                }
                job.wrap.max_width = wrap;
                ui.ctx().fonts_mut(|f| f.layout_job(job))
            };
            let resp = ui.add(
                egui::TextEdit::multiline(&mut self.tabs[i].input_line)
                    .id(editor_id)
                    .desired_width(w)
                    .desired_rows(1)
                    .hint_text("输入命令 · Enter 执行 · Tab 补全 · 以 ? 开头问 AI 生成命令（Ctrl+Shift+A 开面板）")
                    .font(egui::TextStyle::Monospace)
                    .layouter(&mut layouter),
            );
            if resp.changed() {
                // User edited — stop Tab-cycling from a now-stale stem.
                self.tabs[i].comp_stem = None;
            }
            // Keep the bar focused, but only when nothing else owns focus and no
            // modal window is open (so its text fields can be typed into).
            if !modal && ui.memory(|m| m.focused().is_none()) {
                resp.request_focus();
            }
            // egui decides Tab/arrow focus-navigation at the START of the frame,
            // before our consume_key runs — so consuming is too late. Lock those
            // keys to this editor (read next frame's begin_pass) so Tab cycles
            // completions and ↑/↓ browse history instead of moving focus.
            if resp.has_focus() {
                ui.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        resp.id,
                        egui::EventFilter {
                            tab: true,
                            horizontal_arrows: true,
                            vertical_arrows: true,
                            escape: false,
                        },
                    );
                });
            }
            let send_btn = ui.button("发送");
            if send_btn.clicked() {
                send = true;
            }
            let ctrlc_btn = ui.button("Ctrl-C").on_hover_text("中断当前命令");
            if ctrlc_btn.clicked() {
                interrupt = true;
            }
            // Never let Tab park keyboard focus on these buttons (where a later
            // Enter/Space would fire them) — keep focus on the command editor.
            if send_btn.has_focus() {
                ui.memory_mut(|m| m.surrender_focus(send_btn.id));
            }
            if ctrlc_btn.has_focus() {
                ui.memory_mut(|m| m.surrender_focus(ctrlc_btn.id));
            }
            if self.ai_busy && self.ai_inline_tab == Some(i) {
                ui.spinner();
                ui.label(egui::RichText::new("AI 生成中…").color(Color32::GRAY));
            }
        });


        // ↑/↓ move the highlight through the menu. We DON'T overwrite the input —
        // the selection previews as gray ghost text; only confirm commits it.
        let mut move_cursor_end = false;
        if (tab_complete || tab_back) && !candidates.is_empty() {
            let s = &mut self.tabs[i];
            if s.comp_stem.is_none() {
                s.comp_stem = Some(s.input_line.clone());
                s.comp_idx = 0;
            } else if tab_complete {
                s.comp_idx = (s.comp_idx + 1) % candidates.len();
            } else {
                s.comp_idx = (s.comp_idx + candidates.len() - 1) % candidates.len();
            }
        }
        if let Some(c) = pick {
            self.tabs[i].input_line = c;
            self.tabs[i].comp_stem = None;
            move_cursor_end = true;
        }
        // Tab / Enter confirm: take the highlighted (or first) candidate, close menu.
        if accept_completion && !candidates.is_empty() {
            let s = &mut self.tabs[i];
            let idx = if s.comp_stem.is_some() {
                s.comp_idx.min(candidates.len() - 1)
            } else {
                0
            };
            if let Some(c) = candidates.get(idx) {
                s.input_line = c.clone();
                move_cursor_end = true;
            }
            s.comp_stem = None;
        }
        // After applying a candidate, move the caret to the end so further typing
        // appends instead of inserting where the stem cursor was.
        if move_cursor_end {
            let end = self.tabs[i].input_line.chars().count();
            let mut state = egui::TextEdit::load_state(ui.ctx(), editor_id).unwrap_or_default();
            let ccur = egui::text::CCursor::new(end);
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(ccur)));
            state.store(ui.ctx(), editor_id);
        }

        let s = &mut self.tabs[i];
        if hist_up && !s.cmd_history.is_empty() {
            let idx = match s.hist_idx {
                Some(0) => 0,
                Some(n) => n - 1,
                None => s.cmd_history.len() - 1,
            };
            s.hist_idx = Some(idx);
            s.input_line = s.cmd_history[idx].clone();
            s.comp_stem = None;
        }
        if hist_down {
            match s.hist_idx {
                Some(n) if n + 1 < s.cmd_history.len() => {
                    s.hist_idx = Some(n + 1);
                    s.input_line = s.cmd_history[n + 1].clone();
                }
                _ => {
                    s.hist_idx = None;
                    s.input_line.clear();
                }
            }
            s.comp_stem = None;
        }
        if interrupt {
            s.handle.send_input(vec![0x03]);
        }
        let mut ai_query: Option<String> = None;
        let mut to_run: Option<String> = None;
        if send {
            let line = std::mem::take(&mut s.input_line);
            // The editor may have inserted a trailing newline before we caught Enter.
            let line = line.trim_end_matches(['\n', '\r']).to_string();
            s.hist_idx = None;
            s.comp_stem = None;
            // Inline AI: a line starting with "?" (ASCII) or "？" (full-width, what
            // a Chinese IME produces) → generate a command into the bar.
            let trimmed = line.trim_start();
            let ai_rest: Option<String> = trimmed
                .strip_prefix('?')
                .or_else(|| trimmed.strip_prefix('？'))
                .map(|r| r.trim().to_string());
            if let Some(q) = ai_rest {
                if !q.is_empty() {
                    ai_query = Some(q);
                }
            } else {
                to_run = Some(line);
            }
        }
        // `s` borrow ends here; route an inline AI request if one was entered.
        if let Some(q) = ai_query {
            self.start_ai_inline(i, q);
        }
        // Run a real command — but confirm first if it looks destructive.
        if let Some(cmd) = to_run {
            self.dispatch_command(i, cmd);
        }
    }

    /// Run `cmd` on tab `tab`, but pop a confirmation modal first if it looks
    /// destructive/sensitive. Use this for ALL command execution paths (typed,
    /// AI-generated, fix, rerun) so the guard can't be bypassed.
    pub(super) fn dispatch_command(&mut self, tab: usize, cmd: String) {
        match safety::is_dangerous(&cmd) {
            Some(reason) => self.danger_confirm = Some((tab, cmd, reason.to_string())),
            None => self.run_command(tab, cmd),
        }
    }

    /// Push a command to history and send it to tab `tab`'s shell.
    pub(super) fn run_command(&mut self, tab: usize, cmd: String) {
        if tab >= self.tabs.len() {
            return;
        }
        let s = &mut self.tabs[tab];
        let t = cmd.trim().to_string();
        if !t.is_empty() && s.cmd_history.last() != Some(&t) {
            s.cmd_history.push(t);
            if s.cmd_history.len() > 200 {
                s.cmd_history.remove(0);
            }
        }
        let mut bytes = cmd.into_bytes();
        bytes.push(b'\r'); // CR = Enter (PowerShell conpty needs CR; SSH PTYs map CR→NL)
        s.handle.send_input(bytes);
        s.scrollback = 0;
    }
}
