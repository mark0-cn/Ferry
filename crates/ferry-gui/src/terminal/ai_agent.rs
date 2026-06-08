//! AI command bar + multi-step agent loop (NL->command, explain, run->observe->decide).
use super::*;

impl TerminalManager {
    /// Spawn a background Anthropic request; the result is polled in `ai_panel`.
    /// Build the AI endpoint from the current provider / key / model / base URL.
    pub(super) fn ai_endpoint(&self) -> ai::Endpoint {
        let openai = PROVIDERS
            .get(self.ai_provider)
            .map(|p| p.openai)
            .unwrap_or(true);
        ai::Endpoint {
            key: self.ai_key.clone(),
            model: self.ai_model.clone(),
            base_url: self.ai_base.clone(),
            openai,
        }
    }

    /// Redact secrets from text bound for the AI provider, when the toggle is on.
    pub(super) fn redact(&self, text: &str) -> String {
        if self.ai_redact {
            safety::redact_secrets(text)
        } else {
            text.to_string()
        }
    }

    pub(super) fn start_ai(&mut self, system: String, user: String, is_cmd: bool) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.ai_rx = Some(rx);
        self.ai_busy = true;
        self.ai_result.clear();
        self.ai_result_is_cmd = is_cmd;
        let ep = self.ai_endpoint();
        std::thread::spawn(move || {
            let _ = tx.send(ai::ask(&ep, &system, &user));
        });
    }

    /// Active AI: when a command finishes and the input bar is empty, fetch a
    /// likely next command in the background (shown as a dim chip above the input).
    pub(super) fn active_ai_tick(&mut self) {
        if !self.active_ai {
            self.ai_sugg = None;
            self.ai_sugg_rx = None;
            self.ai_sugg_key = None;
            return;
        }
        // Resolve a finished suggestion request.
        if let Some(rx) = self.ai_sugg_rx.as_ref() {
            match rx.try_recv() {
                Ok(Ok(text)) => {
                    let cmd = ai::strip_fence(&text);
                    let cmd = cmd.lines().next().unwrap_or("").trim().to_string();
                    self.ai_sugg = if cmd.is_empty() { None } else { Some(cmd) };
                    self.ai_sugg_rx = None;
                }
                Ok(Err(_)) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.ai_sugg_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        // Fire a fresh request when a new command has finished on the active tab.
        let Some(i) = self.active else { return };
        if i >= self.tabs.len() || self.ai_sugg_rx.is_some() {
            return;
        }
        let ep = self.ai_endpoint();
        if ep.key.trim().is_empty() {
            return;
        }
        let s = &self.tabs[i];
        if !s.connected || !s.input_line.is_empty() {
            return;
        }
        let finished: Vec<&Block> = s.blocks.iter().filter(|b| !b.running).collect();
        let count = finished.len();
        if count == 0 || self.ai_sugg_key == Some((i, count)) {
            return; // nothing finished, or we already handled this state
        }
        self.ai_sugg_key = Some((i, count));
        self.ai_sugg = None;
        self.ai_sugg_tab = Some(i);
        let recent: Vec<String> = s.cmd_history.iter().rev().take(5).rev().cloned().collect();
        let last = finished[count - 1];
        let user = format!(
            "Recent commands:\n{}\nLast command: `{}` (exit {})\nCurrent directory: {}\nSuggest the single most useful next command.",
            recent.join("\n"),
            last.command.trim(),
            last.exit.map(|e| e.to_string()).unwrap_or_else(|| "?".to_string()),
            if s.shell_cwd.is_empty() { "~" } else { s.shell_cwd.as_str() },
        );
        let user = self.redact(&user);
        let (tx, rx) = std::sync::mpsc::channel();
        self.ai_sugg_rx = Some(rx);
        let sys = ai::SYS_NEXT.to_string();
        std::thread::spawn(move || {
            let _ = tx.send(ai::ask(&ep, &sys, &user));
        });
    }

    /// Inline AI from the command bar: turn `query` into a command and drop it
    /// straight back into tab `tab`'s input bar (no window).
    pub(super) fn start_ai_inline(&mut self, tab: usize, query: String) {
        self.ai_inline_tab = Some(tab);
        self.start_ai(ai::SYS_COMMAND.to_string(), query, true);
    }

    /// Poll the background AI request (runs every frame, regardless of the
    /// window being open, so inline "?" requests resolve too).
    pub(super) fn ai_poll(&mut self, ctx: &egui::Context) {
        match self.ai_rx.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok(res)) => {
                self.ai_busy = false;
                self.ai_rx = None;
                let inline = self.ai_inline_tab.take();
                match res {
                    Ok(t) => {
                        let text = if self.ai_result_is_cmd {
                            ai::strip_fence(&t)
                        } else {
                            t
                        };
                        if let Some(tab) = inline {
                            if let Some(s) = self.tabs.get_mut(tab) {
                                s.input_line = text;
                                s.comp_stem = None;
                            }
                        } else {
                            self.ai_result = text;
                        }
                    }
                    Err(e) => {
                        // Surface inline errors in the AI window.
                        if inline.is_some() {
                            self.ai_open = true;
                        }
                        self.ai_result = format!("错误: {e}");
                        self.ai_result_is_cmd = false;
                    }
                }
            }
            Some(Err(std::sync::mpsc::TryRecvError::Empty)) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(120));
            }
            Some(Err(_)) => {
                self.ai_rx = None;
                self.ai_busy = false;
            }
            None => {}
        }
    }

    /// AI command bar window: NL→command and explain-error (multi-vendor).
    pub(super) fn ai_panel(&mut self, ui: &mut egui::Ui) {
        if !self.ai_open {
            return;
        }

        let mut win_open = true;
        let mut generate = false;
        let mut explain = false;
        let mut send_cmd = false;
        let mut start_agent = false;
        let mut save_key = false;
        egui::Window::new("✨ AI 命令栏")
            .collapsible(false)
            .resizable(true)
            .default_width(520.0)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 70.0])
            .open(&mut win_open)
            .show(ui.ctx(), |ui| {
                egui::CollapsingHeader::new("设置（厂商 / API Key / 模型）")
                    .default_open(self.ai_key.trim().is_empty())
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label("厂商");
                            let prev = self.ai_provider;
                            egui::ComboBox::from_id_salt("ai_provider_combo")
                                .selected_text(
                                    PROVIDERS
                                        .get(self.ai_provider)
                                        .map(|p| p.name)
                                        .unwrap_or("?"),
                                )
                                .show_ui(ui, |ui| {
                                    for (idx, p) in PROVIDERS.iter().enumerate() {
                                        ui.selectable_value(&mut self.ai_provider, idx, p.name);
                                    }
                                });
                            if self.ai_provider != prev {
                                // Switched provider: load its base, default model, saved key.
                                let p = &PROVIDERS[self.ai_provider];
                                self.ai_base = p.base.to_string();
                                self.ai_model =
                                    p.models.first().map(|m| m.0).unwrap_or("").to_string();
                                self.ai_key = ssh::load_ai_key_for(p.id).unwrap_or_default();
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("API Key");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.ai_key)
                                    .password(true)
                                    .desired_width(300.0)
                                    .hint_text("API Key"),
                            );
                            if ui.button("保存").clicked() {
                                save_key = true;
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("Base URL");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.ai_base)
                                    .desired_width(340.0)
                                    .hint_text("https://api.example.com/v1"),
                            );
                        });
                        let has_models = PROVIDERS
                            .get(self.ai_provider)
                            .map(|p| !p.models.is_empty())
                            .unwrap_or(false);
                        if has_models {
                            ui.horizontal(|ui| {
                                ui.label("模型");
                                egui::ComboBox::from_id_salt("ai_model_combo")
                                    .selected_text(ai_model_label(self.ai_provider, &self.ai_model))
                                    .show_ui(ui, |ui| {
                                        if let Some(p) = PROVIDERS.get(self.ai_provider) {
                                            for (id, label) in p.models {
                                                ui.selectable_value(
                                                    &mut self.ai_model,
                                                    id.to_string(),
                                                    *label,
                                                );
                                            }
                                        }
                                    });
                            });
                        }
                        ui.horizontal(|ui| {
                            ui.label("或自定义 ID");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.ai_model)
                                    .desired_width(260.0)
                                    .hint_text("模型 ID，如 gpt-4o-mini"),
                            );
                        });
                        ui.label(
                            egui::RichText::new(
                                "Key 按厂商分别 DPAPI 加密存于本机。多数厂商走 OpenAI 兼容接口，\
                                 Anthropic 走 Claude 接口；本地可用 Ollama，其它选「自定义」填 Base URL。",
                            )
                            .size(11.0)
                            .color(Color32::GRAY),
                        );
                    });
                ui.separator();
                ui.label("用自然语言描述要做的事：");
                ui.add(
                    egui::TextEdit::multiline(&mut self.ai_input)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .hint_text("例如：找出占用 8080 端口的进程并杀掉"),
                );
                let has_block = self
                    .active
                    .and_then(|i| self.tabs.get(i))
                    .is_some_and(|t| !t.blocks.is_empty());
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!self.ai_busy, egui::Button::new("⚙ 生成命令"))
                        .clicked()
                    {
                        generate = true;
                    }
                    if ui
                        .add_enabled(
                            !self.ai_busy && has_block,
                            egui::Button::new("🩺 解释最后一条命令的输出"),
                        )
                        .clicked()
                    {
                        explain = true;
                    }
                    if self.ai_busy {
                        ui.spinner();
                        ui.label("思考中…");
                    }
                });
                if ui
                    .add_enabled(
                        self.active.is_some(),
                        egui::Button::new("🤖 代理模式（自动执行 → 读输出 → 迭代）"),
                    )
                    .on_hover_text("把上面的目标交给 AI 代理，逐步执行（每步需确认）")
                    .clicked()
                {
                    start_agent = true;
                }
                ui.separator();
                ui.checkbox(&mut self.active_ai, "💡 主动建议下一条命令 (Active AI)")
                    .on_hover_text(
                        "命令执行完后，根据历史+退出码+目录自动在输入栏上方建议下一条命令\n（每条完成的命令触发一次 AI 请求，会消耗额度）",
                    );
                ui.checkbox(&mut self.ai_redact, "🔒 发送给 AI 前脱敏（屏蔽密钥/令牌/密码）")
                    .on_hover_text(
                        "把输出/上下文发给 AI 之前，自动把 API key、token、password、私钥等替换成 ***",
                    );
                if !self.ai_result.is_empty() {
                    ui.separator();
                    if self.ai_result_is_cmd {
                        ui.label("生成的命令（可编辑后发送）：");
                        ui.add(
                            egui::TextEdit::multiline(&mut self.ai_result)
                                .font(egui::TextStyle::Monospace)
                                .desired_width(f32::INFINITY)
                                .desired_rows(2),
                        );
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(self.active.is_some(), egui::Button::new("▶ 发送到终端"))
                                .clicked()
                            {
                                send_cmd = true;
                            }
                            if ui.button("📋 复制").clicked() {
                                ui.ctx().copy_text(self.ai_result.clone());
                            }
                        });
                    } else {
                        ui.label("解释：");
                        egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                            ui.label(&self.ai_result);
                        });
                        if ui.button("📋 复制").clicked() {
                            ui.ctx().copy_text(self.ai_result.clone());
                        }
                    }
                }
            });

        if save_key {
            let pid = PROVIDERS
                .get(self.ai_provider)
                .map(|p| p.id)
                .unwrap_or("custom");
            ssh::save_ai_key_for(pid, &self.ai_key);
            ssh::save_ai_prefs(pid, &self.ai_base, &self.ai_model);
        }
        if generate && !self.ai_input.trim().is_empty() {
            self.start_ai(ai::SYS_COMMAND.to_string(), self.ai_input.clone(), true);
        }
        if explain {
            if let Some(out) = self
                .active
                .and_then(|i| self.tabs.get(i))
                .and_then(|t| t.blocks.last())
                .map(|b| b.output.clone())
            {
                let out = self.redact(&out);
                self.start_ai(ai::SYS_EXPLAIN.to_string(), out, false);
            }
        }
        if send_cmd {
            if let Some(active) = self.active {
                if active < self.tabs.len() {
                    // AI-generated → always through the destructive-command guard.
                    let cmd = self.ai_result.trim().to_string();
                    self.dispatch_command(active, cmd);
                }
            }
        }
        if start_agent {
            if let Some(tab) = self.active {
                let goal = self.ai_input.trim().to_string();
                if !goal.is_empty() {
                    self.ai_open = false;
                    self.start_agent(tab, goal);
                }
            }
        }
        if !win_open {
            self.ai_open = false;
            // Persist provider/base/model selection (key is saved via 保存).
            let pid = PROVIDERS
                .get(self.ai_provider)
                .map(|p| p.id)
                .unwrap_or("custom");
            ssh::save_ai_prefs(pid, &self.ai_base, &self.ai_model);
        }
    }

    /// Kick off the AI agent for `goal` on tab `tab`.
    pub(super) fn start_agent(&mut self, tab: usize, goal: String) {
        // The agent reads each command's output via OSC 133 blocks, which need
        // shell integration. cmd.exe can't provide it → refuse with a message.
        let supported = self
            .tabs
            .get(tab)
            .map(|s| integration_snippet(s).is_some())
            .unwrap_or(false);
        if !supported {
            self.agent = Some(AgentState {
                tab,
                messages: vec![("user".to_string(), goal)],
                status: AgentStatus::Failed(
                    "该终端无法读取命令输出（cmd 不支持）。请用 WSL / PowerShell / SSH 标签。"
                        .to_string(),
                ),
                await_blocks: None,
            });
            return;
        }
        // Ensure shell integration so we can read each command's block output.
        if let Some(s) = self.tabs.get_mut(tab) {
            s.force_integ = true;
        }
        self.agent = Some(AgentState {
            tab,
            messages: vec![("user".to_string(), goal)],
            status: AgentStatus::Thinking,
            await_blocks: None,
        });
        self.agent_request();
    }

    /// Spawn the next agent AI call from the current message history.
    pub(super) fn agent_request(&mut self) {
        let Some(agent) = &self.agent else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        self.agent_rx = Some(rx);
        let ep = self.ai_endpoint();
        let messages = agent.messages.clone();
        std::thread::spawn(move || {
            let _ = tx.send(ai::ask_chat(&ep, ai::SYS_AGENT, &messages));
        });
    }

    /// Poll the agent AI result, drive the run→observe loop, render its panel.
    pub(super) fn agent_tick(&mut self, ui: &mut egui::Ui) {
        // 1. Receive the AI's next step.
        if let Some(res) = self.agent_rx.as_ref().map(|rx| rx.try_recv()) {
            match res {
                Ok(out) => {
                    self.agent_rx = None;
                    if let Some(agent) = &mut self.agent {
                        match out {
                            Ok(text) => {
                                agent.messages.push(("assistant".to_string(), text.clone()));
                                let t = text.trim();
                                if let Some(rest) = t.strip_prefix("RUN:") {
                                    agent.status = AgentStatus::Confirm(rest.trim().to_string());
                                } else if let Some(rest) = t.strip_prefix("DONE:") {
                                    agent.status = AgentStatus::Done(rest.trim().to_string());
                                } else {
                                    agent.status = AgentStatus::Done(t.to_string());
                                }
                            }
                            Err(e) => agent.status = AgentStatus::Failed(e),
                        }
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(150));
                }
                Err(_) => self.agent_rx = None,
            }
        }

        // 2. If a command is running, watch for its block to complete.
        let mut feedback: Option<String> = None;
        if let Some(agent) = &self.agent {
            if let AgentStatus::Running(_) = agent.status {
                if let (Some(mark), Some(s)) = (agent.await_blocks, self.tabs.get(agent.tab)) {
                    if s.blocks.len() > mark {
                        if let Some(b) = s.blocks.last() {
                            if !b.running {
                                let out = render_output(&b.output);
                                let tail = self.redact(&tail_chars(&out, 4000));
                                feedback = Some(format!(
                                    "exit={} output:\n{}",
                                    b.exit.unwrap_or(-1),
                                    tail
                                ));
                            }
                        }
                    }
                }
            }
        }
        if let Some(fb) = feedback {
            if let Some(agent) = &mut self.agent {
                agent.messages.push(("user".to_string(), fb));
                agent.status = AgentStatus::Thinking;
            }
            self.agent_request();
        }

        // 3. Render the agent panel.
        if self.agent.is_none() {
            return;
        }
        let mut run_cmd: Option<String> = None;
        let mut skip = false;
        let mut stop = false;
        let mut win_open = true;
        egui::Window::new("🤖 AI 代理")
            .open(&mut win_open)
            .default_width(520.0)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 70.0])
            .show(ui.ctx(), |ui| {
                let agent = self.agent.as_ref().unwrap();
                let goal = agent
                    .messages
                    .first()
                    .map(|(_, c)| c.as_str())
                    .unwrap_or("");
                ui.label(egui::RichText::new(format!("目标：{goal}")).strong());
                ui.separator();
                match &agent.status {
                    AgentStatus::Thinking => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("AI 思考中…");
                        });
                    }
                    AgentStatus::Confirm(cmd) => {
                        ui.label("建议执行：");
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(cmd).monospace().color(Color32::from_rgb(120, 200, 140)),
                            )
                            .wrap(),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui.button("▶ 执行").clicked() {
                                run_cmd = Some(cmd.clone());
                            }
                            if ui.button("跳过").clicked() {
                                skip = true;
                            }
                            if ui.button("停止").clicked() {
                                stop = true;
                            }
                        });
                    }
                    AgentStatus::Running(cmd) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(format!("执行中：{cmd}"));
                        });
                        if ui.button("停止").clicked() {
                            stop = true;
                        }
                    }
                    AgentStatus::Done(s) => {
                        ui.label(egui::RichText::new("✓ 完成").color(Color32::from_rgb(90, 200, 120)));
                        ui.label(s);
                        if ui.button("关闭").clicked() {
                            stop = true;
                        }
                    }
                    AgentStatus::Failed(e) => {
                        ui.label(egui::RichText::new(format!("✗ 失败：{e}")).color(Color32::from_rgb(220, 90, 90)));
                        if ui.button("关闭").clicked() {
                            stop = true;
                        }
                    }
                }
            });

        if let Some(cmd) = run_cmd {
            if let Some(tab) = self.agent.as_ref().map(|a| a.tab) {
                if let Some(s) = self.tabs.get_mut(tab) {
                    let mut bytes = cmd.clone().into_bytes();
                    bytes.push(b'\n');
                    s.handle.send_input(bytes);
                    s.scrollback = 0;
                }
                let len = self.tabs.get(tab).map(|s| s.blocks.len()).unwrap_or(0);
                if let Some(agent) = &mut self.agent {
                    agent.await_blocks = Some(len);
                    agent.status = AgentStatus::Running(cmd);
                }
            }
        }
        if skip {
            if let Some(agent) = &mut self.agent {
                agent
                    .messages
                    .push(("user".to_string(), "用户跳过了该命令，请给下一步或 DONE".to_string()));
                agent.status = AgentStatus::Thinking;
            }
            self.agent_request();
        }
        if stop || !win_open {
            self.agent = None;
            self.agent_rx = None;
        }
    }

}
