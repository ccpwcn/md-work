use std::sync::LazyLock;

use super::util::*;
use super::*;
use gpui_kit::base::{Scrollbar, ScrollbarMode};

/// 标题栏「最近的笔记」自定义图标：把原 SVG 的固定灰色改成跟随主题的
/// `currentColor`，并把宽扁的画布裁成正方形，避免按图标尺寸显示时过小。
static RECENT_NOTES_ICON: LazyLock<Arc<[u8]>> = LazyLock::new(|| {
    let raw = include_str!("../../../../assets/最近的笔记.svg");
    let svg = raw
        .replace("fill=\"#8a8a8a\"", "fill=\"currentColor\"")
        .replace("viewBox=\"0 0 1821 1024\"", "viewBox=\"420 0 1000 1000\"")
        .replace("width=\"355.6640625\" height=\"200\"", "");
    Arc::from(svg.into_bytes())
});

const NOTICE_PAGE_SIZE: usize = 20;

/// 从错误文本中找出 Windows 错误码，例如 `(0x80070497)`。
fn notice_error_code(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    for start in 0..bytes.len().saturating_sub(9) {
        if !bytes[start..start + 2].eq_ignore_ascii_case(b"0x") {
            continue;
        }
        let digits = &bytes[start + 2..start + 10];
        if digits.iter().all(u8::is_ascii_hexdigit) {
            return Some(&text[start..start + 10]);
        }
    }
    None
}

fn notice_error_reason(code: &str) -> String {
    match code.to_ascii_lowercase().as_str() {
        "0x80070497" => t!("notice.err_0x80070497").to_string(),
        "0x80070498" => t!("notice.err_0x80070498").to_string(),
        "0x80070005" => t!("notice.err_0x80070005").to_string(),
        "0x80070020" => t!("notice.err_0x80070020").to_string(),
        "0x80070021" => t!("notice.err_0x80070021").to_string(),
        "0x80070057" => t!("notice.err_0x80070057").to_string(),
        "0x8007007a" => t!("notice.err_0x8007007a").to_string(),
        "0x80070070" => t!("notice.err_0x80070070").to_string(),
        _ => t!("notice.err_unknown").to_string(),
    }
}

/// 通知正文之外的弱化说明：错误码原因 + 出错文件路径（若错误里带了）。
fn notice_detail(text: &str) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(code) = notice_error_code(text) {
        parts.push(format!(
            "{}：{}",
            t!("notice.reason"),
            notice_error_reason(code)
        ));
    }
    if let Some(start) = text.find("[target: ") {
        let rest = &text[start + "[target: ".len()..];
        if let Some(end) = rest.find(']') {
            parts.push(format!("{}：{}", t!("notice.target"), &rest[..end]));
        }
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

impl AppShell {
    pub(super) fn notify_with(
        &mut self,
        kind: NoticeKind,
        text: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.notices.push(NoticeItem {
            kind,
            text: text.into(),
            read: false,
            created: Instant::now(),
        });
        if self.notices.len() > 100 {
            self.notices.remove(0);
        }
        cx.notify();
    }

    pub(super) fn notify_info(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.notify_with(NoticeKind::Info, text, cx);
    }

    pub(super) fn notify_success(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.notify_with(NoticeKind::Success, text, cx);
    }

    pub(super) fn notify_warning(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.notify_with(NoticeKind::Warning, text, cx);
    }

    pub(super) fn notify_error(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.notify_with(NoticeKind::Error, text, cx);
    }

    pub(super) fn unread_notices(&self) -> usize {
        self.notices.iter().filter(|item| !item.read).count()
    }

    pub(super) fn render_title(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .h_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .pr_2()
                    .child(
                        div()
                            .text_sm()
                            .font_bold()
                            .child(t!("app.name").to_string()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("app.subtitle").to_string()),
                    ),
            )
            .child(self.render_workspace_switcher(cx))
            .child(titlebar_guard(
                Button::new("title-recent-notes")
                    .ghost()
                    .compact()
                    .icon(Icon::default().data(&RECENT_NOTES_ICON).small())
                    .tooltip(format!("{} (Ctrl+E)", t!("recent.title")))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.recent_notes.is_some() {
                            this.close_recent_notes(window, cx);
                        } else {
                            this.open_recent_notes(window, cx);
                        }
                    })),
            ))
            .child(div().flex_1())
            .child(titlebar_guard({
                let (icon, tooltip, disabled) = match self.active_doc_entity() {
                    None => (
                        IconName::Lock,
                        t!("readonly.no_doc").to_string(),
                        true,
                    ),
                    Some(doc) => {
                        let doc = doc.read(cx);
                        if doc.official.is_some() {
                            (
                                IconName::Lock,
                                t!("official_docs.readonly").to_string(),
                                true,
                            )
                        } else if doc.is_readonly() {
                            (IconName::Lock, t!("readonly.disable").to_string(), false)
                        } else {
                            (IconName::LockOpen, t!("readonly.enable").to_string(), false)
                        }
                    }
                };
                title_icon("title-readonly-toggle", icon, tooltip)
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_active_readonly(cx)))
            }))
            .child(titlebar_guard(
                title_icon(
                    "title-export",
                    IconName::FileOutput,
                    t!("export.title").to_string(),
                )
                .on_click(cx.listener(|this, _, window, cx| this.open_export_dialog(window, cx))),
            ))
            .child(titlebar_guard(
                title_icon(
                    "title-zip-import",
                    IconName::FolderInput,
                    t!("zip.import_label").to_string(),
                )
                .on_click(cx.listener(|this, _, window, cx| this.open_zip_import(window, cx))),
            ))
            .child(titlebar_guard(
                title_icon(
                    "title-html-subset-doc",
                    IconName::Braces,
                    t!("title.html_subset").to_string(),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_official_doc(OfficialDocKind::HtmlSubset, window, cx)
                })),
            ))
            .child(self.render_theme_switcher(cx))
            .child(titlebar_guard(
                title_icon(
                    "title-left-sidebar",
                    IconName::PanelLeft,
                    if self.left_panel_collapsed {
                        t!("panel.expand_left_sidebar").to_string()
                    } else {
                        t!("panel.collapse_left_sidebar").to_string()
                    },
                )
                .disabled(self.panels_in_dock(PanelDock::Left).is_empty())
                .on_click(
                    cx.listener(|this, _, _, cx| this.toggle_dock_expansion(PanelDock::Left, cx)),
                ),
            ))
            .child(titlebar_guard(
                title_icon(
                    "title-right-sidebar",
                    IconName::PanelRight,
                    if self.right_panel_collapsed {
                        t!("panel.expand_right_sidebar").to_string()
                    } else {
                        t!("panel.collapse_right_sidebar").to_string()
                    },
                )
                .disabled(self.panels_in_dock(PanelDock::Right).is_empty())
                .on_click(
                    cx.listener(|this, _, _, cx| this.toggle_dock_expansion(PanelDock::Right, cx)),
                ),
            ))
            .child(titlebar_guard(
                title_icon(
                    "title-settings",
                    IconName::Settings,
                    t!("settings.title").to_string(),
                )
                .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
            ))
            .child(self.render_notification_bell(cx))
            .into_any_element()
    }

    pub(super) fn render_notification_bell(&self, cx: &mut Context<Self>) -> AnyElement {
        let unread = self.unread_notices();
        let open = self.notice_panel;
        let hover = cx.theme().list_hover;
        let active = cx.theme().list_active;
        let danger = cx.theme().danger;
        let danger_foreground = cx.theme().danger_foreground;

        let trigger = div()
            .id("title-notifications")
            .relative()
            .size(px(26.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .cursor_pointer()
            .when(open, |element| element.bg(active))
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(|this, _, _, cx| {
                this.notice_panel = !this.notice_panel;
                if this.notice_panel {
                    this.workspace_menu = false;
                    this.theme_menu = false;
                }
                cx.notify();
            }))
            .child(Icon::new(IconName::Bell).small())
            .when(unread > 0, |element| {
                element.child(
                    div()
                        .absolute()
                        .top(px(1.))
                        .right(px(1.))
                        .min_w(px(14.))
                        .h(px(14.))
                        .px(px(3.))
                        .rounded_full()
                        .bg(danger)
                        .text_color(danger_foreground)
                        .text_xs()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(if unread > 99 {
                            "99+".to_string()
                        } else {
                            unread.to_string()
                        }),
                )
            });

        let mut popup = gpui_kit::base::Popup::new("notifications-popup", trigger)
            .anchor(Anchor::TopRight)
            .offset(px(6.));
        if open {
            popup = popup.content(self.render_notification_panel(cx));
        }
        titlebar_guard(popup)
    }

    pub(super) fn render_notification_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        let popover = cx.theme().popover;
        let foreground = cx.theme().popover_foreground;
        let muted = cx.theme().muted_foreground;
        let hover = cx.theme().list_hover;
        let active_bg = cx.theme().list_active;
        let unread = self.unread_notices();

        let total = self.notices.len();
        let page_count = total.div_ceil(NOTICE_PAGE_SIZE).max(1);
        let page = self.notice_page.min(page_count - 1);
        let rows: Vec<(usize, NoticeKind, String, bool, String, Option<String>)> = self
            .notices
            .iter()
            .enumerate()
            .rev()
            .skip(page * NOTICE_PAGE_SIZE)
            .take(NOTICE_PAGE_SIZE)
            .map(|(index, item)| {
                (
                    index,
                    item.kind,
                    item.text.clone(),
                    item.read,
                    format_notice_age(item.created),
                    notice_detail(&item.text),
                )
            })
            .collect();
        let empty = rows.is_empty();

        let mut list = div().v_flex().w_full().gap_0p5().p_2();
        for (index, kind, text, read, age, detail) in rows {
            let color = notice_color(kind, cx);
            let shell = cx.entity();
            list = list.child(
                div()
                    .id(format!("notice-row-{index}"))
                    .h_flex()
                    .items_start()
                    .gap_2()
                    .w_full()
                    .p_2()
                    .rounded_md()
                    .when(!read, |element| element.bg(active_bg))
                    .hover(move |style| style.bg(hover))
                    .on_click(move |_, _, cx| {
                        shell.update(cx, |this, cx| {
                            if let Some(item) = this.notices.get_mut(index) {
                                item.read = true;
                            }
                            cx.notify();
                        });
                    })
                    .child(
                        Icon::new(notice_icon(kind))
                            .small()
                            .text_color(color)
                            .mt(px(2.)),
                    )
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .when(!read, |element| element.font_medium())
                                    .child(text),
                            )
                            .when_some(detail, |element, detail| {
                                element.child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(detail),
                                )
                            })
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_2()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(age)
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(div().size(px(5.)).rounded_full().bg(if read {
                                                muted
                                            } else {
                                                color
                                            }))
                                            .child(if read {
                                                t!("notice.read").to_string()
                                            } else {
                                                t!("notice.unread").to_string()
                                            }),
                                    ),
                            ),
                    ),
            );
        }

        div()
            .id("notifications-panel")
            .v_flex()
            .w(px(440.))
            .rounded_lg()
            .border_1()
            .border_color(border)
            .bg(popover)
            .text_color(foreground)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.notice_panel = false;
                cx.notify();
            }))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .font_bold()
                            .child(t!("notice.title").to_string()),
                    )
                    .child(
                        Button::new("notice-read-all")
                            .ghost()
                            .compact()
                            .label(t!("notice.mark_all_read").to_string())
                            .disabled(unread == 0)
                            .on_click(cx.listener(|this, _, _, cx| {
                                for item in &mut this.notices {
                                    item.read = true;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("notice-clear")
                            .ghost()
                            .compact()
                            .icon(IconName::Trash)
                            .tooltip(t!("notice.clear").to_string())
                            .disabled(self.notices.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.notices.clear();
                                this.notice_page = 0;
                                this.notice_scroll = ScrollHandle::new();
                                cx.notify();
                            })),
                    ),
            )
            .when(empty, |element| {
                element.child(empty_hint(t!("notice.empty").to_string(), muted))
            })
            .when(!empty, |element| {
                element.child(
                    div()
                        .id("notice-list-viewport")
                        .relative()
                        .h(px(360.))
                        .min_h_0()
                        .flex_none()
                        .child(
                            div()
                                .id("notice-list")
                                .size_full()
                                .overflow_y_scroll()
                                .track_scroll(&self.notice_scroll)
                                .lock_scroll_axis()
                                .child(list),
                        )
                        .child(
                            Scrollbar::vertical(&self.notice_scroll)
                                .mode(ScrollbarMode::Always),
                        ),
                )
            })
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(border)
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!(
                                "{} · {}",
                                format!("{}：{}", t!("notice.total"), total),
                                format!(
                                    "{}：{}/{}",
                                    t!("notice.page"),
                                    page + 1,
                                    page_count
                                ),
                            )),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_1()
                            .child(
                                Button::new("notice-prev-page")
                                    .ghost()
                                    .compact()
                                    .icon(IconName::ChevronLeft)
                                    .tooltip(t!("notice.prev_page").to_string())
                                    .disabled(page == 0)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.notice_page = this.notice_page.saturating_sub(1);
                                        this.notice_scroll = ScrollHandle::new();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("notice-next-page")
                                    .ghost()
                                    .compact()
                                    .icon(IconName::ChevronRight)
                                    .tooltip(t!("notice.next_page").to_string())
                                    .disabled(page + 1 >= page_count)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.notice_page =
                                            (this.notice_page + 1).min(page_count - 1);
                                        this.notice_scroll = ScrollHandle::new();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::notice_error_code;

    #[test]
    fn extracts_windows_error_code_from_notice_text() {
        assert_eq!(
            notice_error_code("扫描工作区失败：无法删除文件。(0x80070497)"),
            Some("0x80070497")
        );
        assert_eq!(
            notice_error_code("no code here"),
            None
        );
    }
}
