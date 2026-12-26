use std::sync::mpsc::{self, TryRecvError};

use super::util::*;
use super::*;
use gpui_kit::component::link::Link;
use mdwork_core::update::{self, ReleaseInfo, UpdateError};

#[derive(Clone)]
pub(super) enum UpdatePhase {
    Idle,
    Checking,
    UpToDate {
        latest: String,
    },
    Available {
        release: ReleaseInfo,
    },
    Downloading {
        release: ReleaseInfo,
        downloaded: u64,
        total: u64,
    },
    Ready {
        release: ReleaseInfo,
        installer: PathBuf,
    },
    Installing {
        release: ReleaseInfo,
    },
    Failed {
        message: String,
        release: Option<ReleaseInfo>,
    },
}

impl UpdatePhase {
    fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading { .. } | Self::Installing { .. }
        )
    }
}

pub(super) struct UpdateState {
    pub(super) phase: UpdatePhase,
    /// 当前可执行文件是否来自安装包（只有安装版才能一键自更新）。
    pub(super) installed: bool,
}

impl UpdateState {
    pub(super) fn new() -> Self {
        let current_exe = std::env::current_exe().unwrap_or_default();
        Self {
            phase: UpdatePhase::Idle,
            installed: update::is_installed_build(&current_exe),
        }
    }
}

enum DownloadMessage {
    Progress(u64, u64),
    Finished(Result<PathBuf, UpdateError>),
}

impl AppShell {
    /// 启动后的静默检查：只有发现新版本或检查失败才写入日志，不打断用户。
    pub(super) fn auto_check_update(&mut self, cx: &mut Context<Self>) {
        if std::env::var_os("MDWORK_DISABLE_UPDATE_CHECK").is_some() {
            return;
        }
        self.start_update_check(false, cx);
    }

    pub(super) fn start_update_check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.update.phase.is_busy() {
            return;
        }
        self.update.phase = UpdatePhase::Checking;
        self.update_generation = self.update_generation.wrapping_add(1);
        let generation = self.update_generation;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { update::check_latest_release() })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.update_generation != generation {
                    return;
                }
                match result {
                    Ok(release) => {
                        if release.is_newer_than(mdwork_core::version()) {
                            let notice = t!(
                                "update.notice_available",
                                version = release.version.to_string()
                            )
                            .to_string();
                            tracing::info!(
                                latest = %release.version,
                                current = mdwork_core::version(),
                                "发现新版本"
                            );
                            this.update.phase = UpdatePhase::Available { release };
                            this.notify_info(notice, cx);
                        } else {
                            let latest = release.version.to_string();
                            this.update.phase = UpdatePhase::UpToDate { latest };
                            if manual {
                                this.notify_success(
                                    t!("update.notice_uptodate").to_string(),
                                    cx,
                                );
                            }
                        }
                    }
                    Err(err) => {
                        let message = err.to_string();
                        tracing::warn!(error = %message, "检查更新失败");
                        if manual {
                            this.update.phase = UpdatePhase::Failed {
                                message: message.clone(),
                                release: None,
                            };
                            this.notify_error(message, cx);
                        } else {
                            this.update.phase = UpdatePhase::Idle;
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn start_update_download(&mut self, cx: &mut Context<Self>) {
        let release = match &self.update.phase {
            UpdatePhase::Available { release } => release.clone(),
            _ => return,
        };
        let Some(asset) = release.installer.clone() else {
            self.notify_warning(t!("update.no_installer_asset").to_string(), cx);
            return;
        };
        if !self.update.installed {
            self.notify_info(t!("update.portable_hint").to_string(), cx);
            return;
        }

        let dest_dir = update::updates_cache_dir();
        self.update_generation = self.update_generation.wrapping_add(1);
        let generation = self.update_generation;
        // 每次下载持有独立的取消标记，取消后立即重试时旧线程不会误读新标记。
        let cancel = Arc::new(AtomicBool::new(false));
        self.update_cancel = cancel.clone();
        let initial_total = asset.size;
        self.update.phase = UpdatePhase::Downloading {
            release: release.clone(),
            downloaded: 0,
            total: initial_total,
        };
        cx.notify();

        let (tx, rx) = mpsc::channel::<DownloadMessage>();
        cx.spawn(async move |this, cx| {
            let task = cx.background_executor().spawn(async move {
                let mut on_progress = |done: u64, total: u64| {
                    let _ = tx.send(DownloadMessage::Progress(done, total));
                };
                let result = update::download_installer(&asset, &dest_dir, &mut on_progress, &cancel);
                let _ = tx.send(DownloadMessage::Finished(result));
            });

            let mut finished: Option<Result<PathBuf, UpdateError>> = None;
            loop {
                let mut progress: Option<(u64, u64)> = None;
                loop {
                    match rx.try_recv() {
                        Ok(DownloadMessage::Progress(done, total)) => progress = Some((done, total)),
                        Ok(DownloadMessage::Finished(result)) => finished = Some(result),
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => break,
                    }
                }

                let mut stale = false;
                let mut done = false;
                let updated = this.update(cx, |this, cx| {
                    if this.update_generation != generation {
                        stale = true;
                        return;
                    }
                    if let Some((downloaded, total)) = progress
                        && let UpdatePhase::Downloading {
                            release,
                            downloaded: _,
                            total: _,
                        } = &this.update.phase
                    {
                        let next = UpdatePhase::Downloading {
                            release: release.clone(),
                            downloaded,
                            total,
                        };
                        this.update.phase = next;
                        cx.notify();
                    }
                    if let Some(result) = finished.take() {
                        done = true;
                        match result {
                            Ok(installer) => {
                                if let UpdatePhase::Downloading { release, .. } = &this.update.phase {
                                    let release = release.clone();
                                    this.update.phase = UpdatePhase::Ready { release, installer };
                                    this.notify_success(
                                        t!("update.notice_downloaded").to_string(),
                                        cx,
                                    );
                                }
                            }
                            Err(UpdateError::Cancelled) => {}
                            Err(err) => {
                                let message = err.to_string();
                                tracing::warn!(error = %message, "下载更新安装包失败");
                                let release = match &this.update.phase {
                                    UpdatePhase::Downloading { release, .. } => Some(release.clone()),
                                    _ => None,
                                };
                                this.update.phase = UpdatePhase::Failed {
                                    message: message.clone(),
                                    release,
                                };
                                this.notify_error(message, cx);
                            }
                        }
                        cx.notify();
                    }
                });
                if updated.is_err() || stale || done {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
            }
            let _ = task.await;
        })
        .detach();
    }

    pub(super) fn cancel_update_download(&mut self, cx: &mut Context<Self>) {
        let UpdatePhase::Downloading { release, .. } = &self.update.phase else {
            return;
        };
        let release = release.clone();
        self.update_cancel.store(true, Ordering::SeqCst);
        self.update_generation = self.update_generation.wrapping_add(1);
        self.update.phase = UpdatePhase::Available { release };
        cx.notify();
    }

    pub(super) fn retry_update_download(&mut self, cx: &mut Context<Self>) {
        let UpdatePhase::Failed {
            release: Some(release),
            ..
        } = &self.update.phase
        else {
            return;
        };
        let release = release.clone();
        self.update.phase = UpdatePhase::Available { release };
        self.start_update_download(cx);
    }

    pub(super) fn discard_downloaded_update(&mut self, cx: &mut Context<Self>) {
        let UpdatePhase::Ready { release, installer } = &self.update.phase else {
            return;
        };
        let release = release.clone();
        let installer = installer.clone();
        if let Err(err) = std::fs::remove_file(&installer)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(error = %err, path = %installer.display(), "删除更新安装包失败");
        }
        self.update.phase = UpdatePhase::Available { release };
        cx.notify();
    }

    /// 先把所有可写且已修改的标签页落盘，确认写完后启动安装助手并退出应用。
    pub(super) fn install_downloaded_update(&mut self, cx: &mut Context<Self>) {
        let UpdatePhase::Ready { release, installer } = &self.update.phase else {
            return;
        };
        let release = release.clone();
        let installer = installer.clone();
        if !self.update.installed {
            self.notify_warning(t!("update.portable_hint").to_string(), cx);
            return;
        }

        let dirty_docs: Vec<Entity<Doc>> = self
            .docs
            .iter()
            .filter(|doc| {
                let doc = doc.read(cx);
                !doc.is_readonly() && doc.dirty
            })
            .cloned()
            .collect();
        for doc in dirty_docs {
            doc.update(cx, |doc, cx| doc.save_now(cx));
        }
        self.persist_session(cx);
        self.save_config(cx);

        self.update_generation = self.update_generation.wrapping_add(1);
        let generation = self.update_generation;
        self.update.phase = UpdatePhase::Installing {
            release: release.clone(),
        };
        cx.notify();

        cx.spawn(async move |this, cx| {
            let deadline = Instant::now() + Duration::from_secs(6);
            loop {
                let outcome = this.update(cx, |this, cx| -> Result<bool, String> {
                    if this.update_generation != generation {
                        return Err(String::new());
                    }
                    let unsaved = this
                        .docs
                        .iter()
                        .chain(this.closing_docs.values())
                        .any(|doc| {
                            let doc = doc.read(cx);
                            !doc.is_readonly() && doc.dirty
                        });
                    if !unsaved {
                        return Ok(true);
                    }
                    if Instant::now() >= deadline {
                        return Err(t!("update.save_timeout").to_string());
                    }
                    Ok(false)
                });
                match outcome {
                    Ok(Ok(true)) => {
                        let launched = update::launch_install_and_restart(&installer);
                        let _ = this.update(cx, |this, cx| {
                            if this.update_generation != generation {
                                return;
                            }
                            match launched {
                                Ok(()) => {
                                    tracing::info!(
                                        installer = %installer.display(),
                                        version = %release.version,
                                        "启动自动更新安装程序"
                                    );
                                    this.notify_info(
                                        t!("update.notice_installing").to_string(),
                                        cx,
                                    );
                                    cx.quit();
                                }
                                Err(err) => {
                                    let message = err.to_string();
                                    tracing::warn!(error = %message, "启动更新安装程序失败");
                                    this.update.phase = UpdatePhase::Failed {
                                        message: message.clone(),
                                        release: Some(release.clone()),
                                    };
                                    this.notify_error(message, cx);
                                    cx.notify();
                                }
                            }
                        });
                        return;
                    }
                    Ok(Ok(false)) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(100))
                            .await;
                    }
                    Ok(Err(message)) => {
                        let _ = this.update(cx, |this, cx| {
                            if this.update_generation != generation {
                                return;
                            }
                            if message.is_empty() {
                                return;
                            }
                            tracing::warn!(error = %message, "更新前保存笔记失败");
                            this.update.phase = UpdatePhase::Failed {
                                message: message.clone(),
                                release: Some(release.clone()),
                            };
                            this.notify_error(message, cx);
                            cx.notify();
                        });
                        return;
                    }
                    Err(_) => return,
                }
            }
        })
        .detach();
    }

    pub(super) fn render_update_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = SettingsPalette::new(cx);
        let phase = self.update.phase.clone();
        let busy = phase.is_busy();
        let installed = self.update.installed;
        let current = mdwork_core::version();

        let check_label = match &phase {
            UpdatePhase::Checking => t!("update.checking").to_string(),
            UpdatePhase::Idle | UpdatePhase::Failed { .. } => t!("update.check").to_string(),
            _ => t!("update.recheck").to_string(),
        };
        let header = div()
            .h_flex()
            .w_full()
            .items_start()
            .gap_2()
            .child(
                div()
                    .v_flex()
                    .gap_0p5()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_bold()
                            .child(t!("settings.about.update").to_string()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .child(t!("settings.about.update_hint").to_string()),
                    ),
            )
            .child(
                Button::new("settings-about-update-check")
                    .outline()
                    .compact()
                    .icon(IconName::RefreshCw)
                    .label(check_label)
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.start_update_check(true, cx))),
            );

        let status_row = |icon: IconName, color: gpui_kit::Hsla, text: String| {
            div()
                .h_flex()
                .w_full()
                .items_start()
                .gap_2()
                .child(Icon::new(icon).small().text_color(color))
                .child(div().flex_1().min_w_0().text_xs().child(text))
                .into_any_element()
        };

        let mut body = div().v_flex().w_full().gap_2().child(header);

        match &phase {
            UpdatePhase::Idle => {
                body = body.child(status_row(
                    IconName::RefreshCw,
                    p.muted,
                    t!("update.status.idle", version = current.to_string()).to_string(),
                ));
            }
            UpdatePhase::Checking => {
                body = body.child(status_row(
                    IconName::Loader,
                    p.accent,
                    t!("update.status.checking").to_string(),
                ));
            }
            UpdatePhase::UpToDate { latest } => {
                body = body.child(status_row(
                    IconName::CircleCheck,
                    p.success,
                    t!("update.status.uptodate", version = latest.clone()).to_string(),
                ));
            }
            UpdatePhase::Available { release } => {
                let mut details = div().v_flex().w_full().gap_2().child(status_row(
                    IconName::Sparkles,
                    p.accent,
                    t!(
                        "update.status.available",
                        version = release.version.to_string(),
                        current = current.to_string()
                    )
                    .to_string(),
                ));
                if !release.notes.is_empty() {
                    details = details.child(render_release_notes(&release.notes, p));
                }
                details = details.child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .child(Icon::new(IconName::Link).small().text_color(p.muted))
                        .child(
                            Link::new("settings-about-update-release-link")
                                .href(release.html_url.clone())
                                .text_xs()
                                .child(t!("update.view_release").to_string()),
                        ),
                );
                let mut actions = div().h_flex().w_full().items_center().justify_end().gap_2();
                if installed && release.installer.is_some() {
                    actions = actions.child(
                        Button::new("settings-about-update-download")
                            .primary()
                            .compact()
                            .icon(IconName::Download)
                            .label(t!("update.download_install").to_string())
                            .on_click(cx.listener(|this, _, _, cx| this.start_update_download(cx))),
                    );
                } else {
                    let hint = if installed {
                        t!("update.no_installer_hint").to_string()
                    } else {
                        t!("update.portable_hint").to_string()
                    };
                    details = details.child(div().text_xs().text_color(p.muted).child(hint));
                    let url = release.html_url.clone();
                    actions = actions.child(
                        Button::new("settings-about-update-release")
                            .primary()
                            .compact()
                            .icon(IconName::ExternalLink)
                            .label(t!("update.open_release").to_string())
                            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url))),
                    );
                }
                body = body.child(details).child(actions);
            }
            UpdatePhase::Downloading {
                release,
                downloaded,
                total,
            } => {
                let version = release.version.to_string();
                let text = if *total > 0 {
                    t!(
                        "update.status.downloading",
                        version = version,
                        done = format_bytes(*downloaded),
                        total = format_bytes(*total)
                    )
                    .to_string()
                } else {
                    t!(
                        "update.status.downloading_unknown",
                        version = version,
                        done = format_bytes(*downloaded)
                    )
                    .to_string()
                };
                let mut details = div().v_flex().w_full().gap_2().child(status_row(
                    IconName::Download,
                    p.accent,
                    text,
                ));
                if *total > 0 {
                    let ratio = (*downloaded as f32 / *total as f32).clamp(0.0, 1.0);
                    details = details.child(
                        div()
                            .w_full()
                            .h(px(6.))
                            .rounded_full()
                            .bg(p.track)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .bg(p.accent)
                                    .w(relative(ratio)),
                            ),
                    );
                }
                details = details.child(
                    div().h_flex().w_full().justify_end().child(
                        Button::new("settings-about-update-cancel")
                            .outline()
                            .compact()
                            .icon(IconName::X)
                            .label(t!("update.cancel_download").to_string())
                            .on_click(
                                cx.listener(|this, _, _, cx| this.cancel_update_download(cx)),
                            ),
                    ),
                );
                body = body.child(details);
            }
            UpdatePhase::Ready { release, .. } => {
                let details = div()
                    .v_flex()
                    .w_full()
                    .gap_2()
                    .child(status_row(
                        IconName::CircleCheck,
                        p.success,
                        t!(
                            "update.status.ready",
                            version = release.version.to_string()
                        )
                        .to_string(),
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .child(t!("update.ready_hint").to_string()),
                    )
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("settings-about-update-discard")
                                    .outline()
                                    .compact()
                                    .label(t!("update.discard").to_string())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.discard_downloaded_update(cx)
                                    })),
                            )
                            .child(
                                Button::new("settings-about-update-install")
                                    .primary()
                                    .compact()
                                    .icon(IconName::PackageCheck)
                                    .label(t!("update.install_now").to_string())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.install_downloaded_update(cx)
                                    })),
                            ),
                    );
                body = body.child(details);
            }
            UpdatePhase::Installing { release } => {
                body = body.child(status_row(
                    IconName::Loader,
                    p.accent,
                    t!(
                        "update.status.installing",
                        version = release.version.to_string()
                    )
                    .to_string(),
                ));
            }
            UpdatePhase::Failed { message, release } => {
                let mut details = div()
                    .v_flex()
                    .w_full()
                    .gap_2()
                    .child(status_row(IconName::CircleAlert, p.danger, message.clone()));
                if let Some(release) = release {
                    details = details.child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(Icon::new(IconName::Link).small().text_color(p.muted))
                            .child(
                                Link::new("settings-about-update-release-link")
                                    .href(release.html_url.clone())
                                    .text_xs()
                                    .child(t!("update.view_release").to_string()),
                            ),
                    );
                    let mut actions =
                        div().h_flex().w_full().items_center().justify_end().gap_2();
                    if installed && release.installer.is_some() {
                        actions = actions.child(
                            Button::new("settings-about-update-retry")
                                .primary()
                                .compact()
                                .icon(IconName::Download)
                                .label(t!("update.retry_download").to_string())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.retry_update_download(cx)
                                })),
                        );
                    } else {
                        let url = release.html_url.clone();
                        actions = actions.child(
                            Button::new("settings-about-update-release")
                                .primary()
                                .compact()
                                .icon(IconName::ExternalLink)
                                .label(t!("update.open_release").to_string())
                                .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url))),
                        );
                    }
                    details = details.child(actions);
                }
                body = body.child(details);
            }
        }

        div()
            .v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(p.border)
            .child(body)
            .into_any_element()
    }
}

fn render_release_notes(notes: &str, p: SettingsPalette) -> AnyElement {
    const MAX_LINES: usize = 10;
    let lines: Vec<&str> = notes.lines().collect();
    let truncated = lines.len() > MAX_LINES;
    let mut block = div()
        .v_flex()
        .w_full()
        .gap_0p5()
        .p_2()
        .rounded_md()
        .border_1()
        .border_color(p.border)
        .bg(p.track.opacity(0.5))
        .text_xs();
    for line in lines.iter().take(MAX_LINES) {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            block = block.child(div().h(px(4.)));
        } else {
            block = block.child(div().child(trimmed.to_string()));
        }
    }
    if truncated {
        block = block.child(
            div()
                .text_color(p.muted)
                .child(t!("update.notes_truncated").to_string()),
        );
    }
    block.into_any_element()
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    let value = bytes as f64;
    if value >= MB {
        format!("{:.1} MB", value / MB)
    } else {
        format!("{:.0} KB", value / KB)
    }
}

#[cfg(test)]
mod tests {
    // 不能 `use super::*`：GPUI 的通配导入会遮蔽内置的 `#[test]`。
    use super::{UpdatePhase, format_bytes};
    use mdwork_core::update;

    #[test]
    fn formats_download_progress_sizes() {
        assert_eq!(format_bytes(0), "0 KB");
        assert_eq!(format_bytes(1536), "2 KB");
        assert_eq!(format_bytes(52_428_800), "50.0 MB");
        assert_eq!(format_bytes(1_048_576), "1.0 MB");
    }

    #[test]
    fn busy_phases_disable_update_actions() {
        let release = update::ReleaseInfo {
            tag: "v9.9.9".to_string(),
            version: update::Version::parse("9.9.9").unwrap(),
            name: "9.9.9".to_string(),
            notes: String::new(),
            html_url: update::RELEASES_PAGE_URL.to_string(),
            published_at: None,
            installer: None,
            portable: None,
        };
        assert!(!UpdatePhase::Idle.is_busy());
        assert!(UpdatePhase::Checking.is_busy());
        assert!(UpdatePhase::Downloading {
            release: release.clone(),
            downloaded: 0,
            total: 1,
        }
        .is_busy());
        assert!(UpdatePhase::Installing { release: release.clone() }.is_busy());
        assert!(!UpdatePhase::Available { release }.is_busy());
    }
}
