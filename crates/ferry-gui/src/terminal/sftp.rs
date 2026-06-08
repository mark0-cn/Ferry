//! SFTP file browser view (the left panel Files tab).
use super::*;

impl TerminalManager {
    pub(super) fn sftp_view(&mut self, ui: &mut egui::Ui, i: usize) {
        enum Act {
            List(String),
            Download(String),
            DownloadDir(String),
            Mkdir(String),
            Delete(String, bool),
            Rename(String, String),
            Chmod(String, u32),
            Edit(String),
        }
        let cwd = self.tabs[i].cwd.clone();
        let status = self.tabs[i].sftp_status.clone();
        let mut entries = self.tabs[i].entries.clone();
        let progress = self.tabs[i].sftp_progress;
        let mut new_dir = self.tabs[i].new_dir.clone();
        let mut renaming = self.tabs[i].renaming.clone();
        let mut follow = self.tabs[i].follow_cwd;
        let mut show_hidden = self.tabs[i].sftp_show_hidden;
        let mut sort = self.tabs[i].sftp_sort;
        let shell_cwd = self.tabs[i].shell_cwd.clone();
        let mut act: Option<Act> = None;
        let mut uploads: Vec<(std::path::PathBuf, String)> = Vec::new();
        let mut dir_uploads: Vec<(std::path::PathBuf, String)> = Vec::new();
        let mut start_rename: Option<String> = None;
        let mut start_chmod: Option<(String, u32)> = None;

        // Apply hidden filter + sort (dirs always first).
        if !show_hidden {
            entries.retain(|e| !e.name.starts_with('.'));
        }
        entries.sort_by(|a, b| {
            b.is_dir.cmp(&a.is_dir).then_with(|| match sort {
                1 => b.size.cmp(&a.size),
                2 => b.mtime.cmp(&a.mtime),
                _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            })
        });

        // Drag-and-drop upload to the current directory (files and folders).
        let dropped: Vec<std::path::PathBuf> = ui
            .ctx()
            .input(|inp| inp.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        for p in dropped {
            let name = file_name(&p);
            if p.is_dir() {
                dir_uploads.push((p, join(&cwd, &name)));
            } else if p.is_file() {
                uploads.push((p, join(&cwd, &name)));
            }
        }

        ui.horizontal_wrapped(|ui| {
            if ui.button("⬆ 上级").clicked() {
                act = Some(Act::List(parent_path(&cwd)));
            }
            if ui.button("🔄 刷新").clicked() {
                act = Some(Act::List(cwd.clone()));
            }
            if ui.button("📤 上传文件…").clicked() {
                if let Some(p) = rfd::FileDialog::new().pick_file() {
                    let name = file_name(&p);
                    uploads.push((p, join(&cwd, &name)));
                }
            }
            if ui.button("📁 上传文件夹…").clicked() {
                if let Some(p) = rfd::FileDialog::new().pick_folder() {
                    let name = file_name(&p);
                    dir_uploads.push((p, join(&cwd, &name)));
                }
            }
            if ui
                .button("📂 下载目录")
                .on_hover_text("打开本地下载文件夹（文件默认下载到这里）")
                .clicked()
            {
                let _ = open::that(downloads_dir());
            }
            ui.separator();
            ui.add(
                egui::TextEdit::singleline(&mut new_dir)
                    .hint_text("新文件夹名")
                    .desired_width(120.0),
            );
            if ui.button("📁+ 新建").clicked() {
                let n = new_dir.trim().to_string();
                if !n.is_empty() {
                    act = Some(Act::Mkdir(join(&cwd, &n)));
                    new_dir.clear();
                }
            }
            ui.separator();
            ui.checkbox(&mut follow, "🔗 跟随终端")
                .on_hover_text("终端 cd 到新目录时文件面板自动切换\n（首次开启会向 shell 注入一条 OSC7 脚本，bash/zsh 适用）");
            ui.separator();
            ui.checkbox(&mut show_hidden, "👁 隐藏文件");
            egui::ComboBox::from_id_salt("sftp_sort")
                .selected_text(match sort {
                    1 => "按大小",
                    2 => "按时间",
                    _ => "按名称",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut sort, 0, "按名称");
                    ui.selectable_value(&mut sort, 1, "按大小");
                    ui.selectable_value(&mut sort, 2, "按时间");
                });
        });
        ui.label(egui::RichText::new(format!("📂 {cwd}")).monospace());
        if let Some((done, total)) = progress {
            let frac = if total > 0 {
                (done as f32 / total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            ui.add(
                egui::ProgressBar::new(frac)
                    .desired_width(320.0)
                    .text(format!("{} / {}", human_size(done), human_size(total))),
            );
        } else if !status.is_empty() {
            ui.label(egui::RichText::new(&status).color(Color32::GRAY));
        }
        ui.label(
            egui::RichText::new("可把本地文件拖进来上传")
                .size(11.0)
                .color(Color32::GRAY),
        );
        ui.separator();

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for e in &entries {
                ui.horizontal(|ui| {
                    let is_renaming = matches!(&renaming, Some((orig, _)) if orig == &e.name);
                    if is_renaming {
                        if let Some((_, buf)) = renaming.as_mut() {
                            ui.add(egui::TextEdit::singleline(buf).desired_width(180.0));
                        }
                        if ui.button("✓").clicked() {
                            if let Some((orig, buf)) = renaming.take() {
                                let to = buf.trim().to_string();
                                if !to.is_empty() && to != orig {
                                    act = Some(Act::Rename(join(&cwd, &orig), join(&cwd, &to)));
                                }
                            }
                        }
                        if ui.button("×").clicked() {
                            renaming = None;
                        }
                        return;
                    }
                    if e.is_dir {
                        if ui.button(format!("📁 {}/", e.name)).clicked() {
                            act = Some(Act::List(join(&cwd, &e.name)));
                        }
                        if ui.small_button("下载").on_hover_text("下载整个文件夹").clicked() {
                            act = Some(Act::DownloadDir(join(&cwd, &e.name)));
                        }
                    } else {
                        if ui.button(format!("📄 {}", e.name)).clicked() {
                            act = Some(Act::Download(join(&cwd, &e.name)));
                        }
                        ui.label(
                            egui::RichText::new(human_size(e.size))
                                .color(Color32::GRAY)
                                .size(11.5),
                        );
                    }
                    // Permission bits (click to chmod).
                    let perm_lbl = if e.perms > 0 {
                        format!("{:03o}", e.perms & 0o777)
                    } else {
                        "---".to_string()
                    };
                    if ui
                        .small_button(perm_lbl)
                        .on_hover_text("修改权限 (chmod)")
                        .clicked()
                    {
                        start_chmod = Some((e.name.clone(), e.perms));
                    }
                    if !e.is_dir
                        && ui
                            .small_button("✎")
                            .on_hover_text("下载到本地编辑器，改完一键回传")
                            .clicked()
                    {
                        act = Some(Act::Edit(join(&cwd, &e.name)));
                    }
                    if ui.small_button("✏").clicked() {
                        start_rename = Some(e.name.clone());
                    }
                    if ui.small_button("🗑").clicked() {
                        act = Some(Act::Delete(join(&cwd, &e.name), e.is_dir));
                    }
                });
            }
        });

        // Files currently checked out for local editing.
        let mut reupload: Vec<(std::path::PathBuf, String)> = Vec::new();
        let mut remove_edit: Option<usize> = None;
        if !self.tabs[i].sftp_edits.is_empty() {
            ui.separator();
            ui.label(egui::RichText::new("✎ 编辑中（本地）").strong());
            let edits = self.tabs[i].sftp_edits.clone();
            for (idx, (local, remote)) in edits.iter().enumerate() {
                ui.horizontal(|ui| {
                    let name = remote.rsplit('/').next().unwrap_or("file");
                    ui.label(egui::RichText::new(name).monospace());
                    if ui.small_button("📝 打开").on_hover_text(local.display().to_string()).clicked() {
                        let _ = open::that(local);
                    }
                    if ui.small_button("⬆ 上传改动").clicked() {
                        reupload.push((local.clone(), remote.clone()));
                    }
                    if ui.small_button("✕").on_hover_text("从编辑列表移除").clicked() {
                        remove_edit = Some(idx);
                    }
                });
            }
        }

        if let Some(n) = start_rename {
            renaming = Some((n.clone(), n));
        }
        if let Some((name, mode)) = start_chmod {
            self.tabs[i].sftp_chmod = Some((name, format!("{:03o}", mode & 0o777)));
        }
        self.tabs[i].sftp_show_hidden = show_hidden;
        self.tabs[i].sftp_sort = sort;
        self.tabs[i].new_dir = new_dir;
        self.tabs[i].renaming = renaming;
        if let Some(idx) = remove_edit {
            if idx < self.tabs[i].sftp_edits.len() {
                self.tabs[i].sftp_edits.remove(idx);
            }
        }

        // chmod dialog.
        if self.tabs[i].sftp_chmod.is_some() {
            let mut open = true;
            let mut apply = false;
            let mut cancel = false;
            egui::Window::new("修改权限 (chmod)")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .open(&mut open)
                .show(ui.ctx(), |ui| {
                    let (name, buf) = self.tabs[i].sftp_chmod.as_mut().unwrap();
                    ui.label(egui::RichText::new(name.as_str()).monospace());
                    ui.horizontal(|ui| {
                        ui.label("八进制 (如 644 / 755)：");
                        ui.add(egui::TextEdit::singleline(buf).desired_width(80.0));
                    });
                    ui.horizontal(|ui| {
                        if ui.button("应用").clicked() {
                            apply = true;
                        }
                        if ui.button("取消").clicked() {
                            cancel = true;
                        }
                    });
                });
            if apply {
                if let Some((name, buf)) = self.tabs[i].sftp_chmod.take() {
                    if let Ok(mode) = u32::from_str_radix(buf.trim(), 8) {
                        act = Some(Act::Chmod(join(&cwd, &name), mode));
                    }
                }
            } else if cancel || !open {
                self.tabs[i].sftp_chmod = None;
            }
        }
        // Apply the follow toggle; switching it on jumps to the shell's cwd now.
        // (Shell integration is injected centrally in pump_events.)
        let was_follow = self.tabs[i].follow_cwd;
        self.tabs[i].follow_cwd = follow;
        if follow && !was_follow {
            if shell_cwd.is_empty() {
                self.tabs[i].sftp_status = "已启用跟随（下一个提示符生效）".to_string();
            } else {
                self.tabs[i].follow_last = shell_cwd.clone();
                act = Some(Act::List(shell_cwd));
            }
        }

        let mut new_edit: Option<(std::path::PathBuf, String)> = None;
        if let Some(sf) = &self.tabs[i].sftp {
            for (local, remote) in uploads {
                sf.upload(local, remote);
            }
            for (local, remote) in dir_uploads {
                sf.upload_dir(local, remote);
            }
            for (local, remote) in reupload {
                sf.upload(local, remote);
            }
            if let Some(act) = act {
                match act {
                    Act::List(p) => sf.list(p),
                    Act::Download(remote) => {
                        let name = remote.rsplit('/').next().unwrap_or("file").to_string();
                        sf.download(remote, downloads_dir().join(name));
                    }
                    Act::DownloadDir(remote) => {
                        let name = remote.rsplit('/').next().unwrap_or("dir").to_string();
                        sf.download_dir(remote, downloads_dir().join(name));
                    }
                    Act::Mkdir(p) => sf.mkdir(p),
                    Act::Delete(p, is_dir) => sf.delete(p, is_dir),
                    Act::Rename(from, to) => sf.rename(from, to),
                    Act::Chmod(p, mode) => sf.chmod(p, mode),
                    Act::Edit(remote) => {
                        let name = remote.rsplit('/').next().unwrap_or("file").to_string();
                        let temp = std::env::temp_dir().join(format!("ferry_edit_{name}"));
                        sf.download(remote.clone(), temp.clone());
                        new_edit = Some((temp, remote));
                    }
                }
            }
        }
        if let Some(e) = new_edit {
            if !self.tabs[i].sftp_edits.iter().any(|(_, r)| r == &e.1) {
                self.tabs[i].sftp_edits.push(e);
            }
        }
    }

}
