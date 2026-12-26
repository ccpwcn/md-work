//! 编辑器右键菜单。
//!
//! `gpui-component` 的自定义菜单会完全替换内置菜单，因此这里按编辑器的
//! 能力状态重新拼出查找/替换与剪切/复制/粘贴/全选，保证只读笔记仍可
//! 复制与查找，但不会出现可以改写正文的可用项。

use gpui_kit::base::input::{Copy, Cut, Paste, SelectAll};
use gpui_kit::component::input::EditorState;
use gpui_kit::component::native_menu::NativeMenu;
use gpui_kit::{App, Entity};
use rust_i18n::t;

pub(super) fn build_editor_context_menu(
    menu: NativeMenu,
    editor: &Entity<EditorState>,
    cx: &App,
) -> NativeMenu {
    let capabilities = editor.read(cx).context_menu_capabilities();
    let disabled = capabilities.is_disabled();
    let editable = capabilities.is_editable();
    let copyable = capabilities.is_copyable();
    menu.menu_with_disabled(
        t!("editor.menu.find").to_string(),
        disabled,
        Box::new(crate::FindInNote),
    )
    .menu_with_disabled(
        t!("editor.menu.replace").to_string(),
        !editable,
        Box::new(crate::ReplaceInNote),
    )
    .separator()
    .menu_with_disabled(
        t!("editor.menu.cut").to_string(),
        !(editable && copyable),
        Box::new(Cut),
    )
    .menu_with_disabled(
        t!("editor.menu.copy").to_string(),
        !copyable,
        Box::new(Copy),
    )
    .menu_with_disabled(
        t!("editor.menu.paste").to_string(),
        !editable,
        Box::new(Paste),
    )
    .separator()
    .menu_with_disabled(
        t!("editor.menu.select_all").to_string(),
        disabled,
        Box::new(SelectAll),
    )
}
