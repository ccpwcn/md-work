use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui_kit::base::input::Position;
use gpui_kit::component::input::{EditorState, InputEvent};
use gpui_kit::*;
use mdwork_core::atomic::write_atomic;
use mdwork_core::doc::{self, DecodedDoc, Eol, TextEncoding};
use mdwork_core::notebook;
use mdwork_core::{Notebook, Result};
use uuid::Uuid;

use crate::dirty::DirtyRegistry;
use crate::official_docs::OfficialDocKind;

const AUTOSAVE_DELAY: Duration = Duration::from_millis(800);
const SNAPSHOT_DELAY: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub enum DocOrigin {
    Notebook { id: Uuid, name: String },
    External,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskConflict {
    /// The file changed on disk while the buffer had unsaved edits.
    Modified,
    /// The file disappeared from disk.
    Removed,
}

/// Outcome of an asynchronous save, so the shell can close tabs safely and
/// surface failures without the editor blocking on the disk.
#[derive(Debug, Clone)]
pub enum DocEvent {
    Saved { clean: bool },
    SaveFailed { error: String },
}

pub struct Doc {
    pub notebook_id: Option<Uuid>,
    pub notebook_name: String,
    pub notebook_root: Option<PathBuf>,
    pub rel_path: String,
    pub path: PathBuf,
    pub encoding: TextEncoding,
    pub bom: bool,
    pub eol: Eol,
    pub editor: Entity<EditorState>,
    pub dirty: bool,
    pub error: Option<String>,
    pub conflict: Option<DiskConflict>,
    /// 编辑/预览模式属于当前标签，而不是整个窗口。
    pub preview_mode: bool,
    /// 用户为这篇笔记打开的只读模式：仍可切换预览/编辑、查找和复制，
    /// 但任何写入正文或保存到磁盘的路径都会被拒绝。
    pub readonly: bool,
    /// 非 `None` 表示这是随安装包发布的官方说明文档：强制预览只读，
    /// 正文来自编译期内置副本，任何保存/编辑路径都会被拒绝。
    pub official: Option<OfficialDocKind>,
    pub base_hash: String,
    pub autosave: bool,
    pub registry: DirtyRegistry,
    revision: u64,
    save_scheduled: bool,
    snapshot_pending: bool,
    saving: bool,
    save_again: bool,
    save_hold: bool,
    /// Highest revision known to be on disk, shared with the writer thread so
    /// recovery snapshots queued behind a save do not resurrect stale text.
    saved_revision: Arc<AtomicU64>,
}

impl Doc {
    #[expect(
        clippy::too_many_arguments,
        reason = "文档构造参数来自打开流程，拆成结构体只会把同样的字段搬运一遍"
    )]
    pub fn new(
        origin: DocOrigin,
        notebook_root: Option<PathBuf>,
        rel_path: String,
        path: PathBuf,
        decoded: DecodedDoc,
        base_hash: String,
        autosave: bool,
        registry: DirtyRegistry,
        official: Option<OfficialDocKind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("markdown")
                .line_number(true)
                .soft_wrap(true)
                .searchable(true)
                .replaceable(true)
                .default_value(decoded.text.clone())
        });
        // gpui-base 的 builder `readonly` 不对外暴露；实体创建后用公开
        // setter 打开只读，作为「预览 + 保存拦截」之外的又一层保护。
        if official.is_some() {
            editor.update(cx, |editor, cx| editor.set_readonly(true, cx));
        }

        cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
            if this.is_readonly() || !matches!(event, InputEvent::Change) {
                return;
            }
            this.dirty = true;
            this.revision += 1;
            this.sync_dirty_marker();
            cx.notify();
            this.schedule_autosave(cx);
            this.schedule_snapshot(cx);
        })
        .detach();

        let (notebook_id, notebook_name) = match origin {
            DocOrigin::Notebook { id, name } => (Some(id), name),
            DocOrigin::External => (None, String::new()),
        };

        Self {
            notebook_id,
            notebook_name,
            notebook_root,
            rel_path,
            path,
            encoding: decoded.encoding,
            bom: decoded.bom,
            eol: decoded.eol,
            editor,
            dirty: false,
            error: None,
            conflict: None,
            preview_mode: official.is_some(),
            readonly: false,
            official,
            base_hash,
            autosave: official.is_none() && autosave,
            registry,
            revision: 0,
            save_scheduled: false,
            snapshot_pending: false,
            saving: false,
            save_again: false,
            save_hold: false,
            saved_revision: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Mirrors the dirty flag into the marker file the MCP server reads.
    fn sync_dirty_marker(&self) {
        let Some(notebook_id) = self.notebook_id else {
            return;
        };
        if self.dirty {
            self.registry.mark(notebook_id, &self.rel_path);
        } else {
            self.registry.clear(notebook_id, &self.rel_path);
        }
    }

    fn persist_encoding(&self) {
        let Some(root) = self.notebook_root.clone() else {
            return;
        };
        let hint = doc::EncodingHint {
            encoding: self.encoding,
            bom: self.bom,
            eol: self.eol,
        };
        let rel_path = self.rel_path.clone();
        crate::disk::enqueue(move || {
            if let Err(err) = notebook::store_encoding_hint(&root, &rel_path, hint) {
                tracing::warn!(
                    path = %rel_path,
                    error = %err,
                    "写入编码记录失败"
                );
            }
        });
    }

    /// Bumps whenever the buffer text changes, so derived state such as the
    /// preview IR can be cached without hashing the whole note every frame.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn text(&self, cx: &App) -> SharedString {
        self.editor.read(cx).value()
    }

    pub fn cursor(&self, cx: &App) -> (u32, u32) {
        let position = self.editor.read(cx).cursor_position();
        (position.line, position.character)
    }

    pub fn set_cursor(
        &mut self,
        line: u32,
        column: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            editor.set_cursor_position(Position::new(line, column), window, cx)
        });
    }

    /// 官方说明文档与用户开启只读模式的笔记都不可修改或保存。
    pub fn is_readonly(&self) -> bool {
        self.official.is_some() || self.readonly
    }

    /// 切换用户只读模式；官方说明文档始终保持只读，不能被解锁。
    pub fn set_readonly(&mut self, readonly: bool, cx: &mut Context<Self>) {
        if self.official.is_some() || self.readonly == readonly {
            return;
        }
        self.readonly = readonly;
        self.editor
            .update(cx, |editor, cx| editor.set_readonly(readonly, cx));
        if readonly {
            self.autosave = false;
            // 不清理 `save_again`：锁定时可能还有上一轮保存正在进行，
            // 锁定前已敲入的内容要在 `finish_save` 里强制冲刷完。
        }
        cx.notify();
    }

    /// Inserts text at the caret (replacing a selection) and marks the doc
    /// dirty through the editor's change event.
    pub fn insert_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_readonly() {
            return;
        }
        self.editor.update(cx, |editor, cx| {
            editor.replace(text.to_string(), window, cx);
        });
    }

    pub fn title(&self) -> String {
        Path::new(&self.rel_path)
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.rel_path.clone())
    }

    /// Points the buffer at a renamed/moved file without touching its contents.
    /// The caller holds saves while the rename runs, then releases them.
    pub fn rebase(&mut self, rel_path: String, path: PathBuf) {
        self.rebase_with_notebook(None, rel_path, path);
    }

    /// Like [`Self::rebase`], optionally switching the owning notebook (cross-notebook move).
    pub fn rebase_with_notebook(
        &mut self,
        notebook: Option<(Uuid, String, PathBuf)>,
        rel_path: String,
        path: PathBuf,
    ) {
        let previous = std::mem::replace(&mut self.rel_path, rel_path);
        let previous_id = self.notebook_id;
        let previous_root = self.notebook_root.clone();
        self.path = path;
        self.conflict = None;
        if let Some((id, name, root)) = notebook {
            self.notebook_id = Some(id);
            self.notebook_name = name;
            self.notebook_root = Some(root);
        }
        if self.dirty {
            if let Some(old_id) = previous_id {
                self.registry.clear(old_id, &previous);
            }
            if let Some(new_id) = self.notebook_id {
                self.registry.mark(new_id, &self.rel_path);
            }
        }
        if let Some(root) = previous_root {
            let rel_path = previous.clone();
            crate::disk::enqueue(move || {
                let _ = notebook::remove_encoding_hint(&root, &rel_path);
            });
        }
        self.persist_encoding();
    }

    /// Prevents autosaves while the file is being renamed on disk.
    pub fn hold_saves(&mut self) {
        self.save_hold = true;
    }

    /// Re-enables saving and flushes anything typed while the hold was active.
    pub fn release_saves(&mut self, cx: &mut Context<Self>) {
        self.save_hold = false;
        self.flush_pending_save(cx);
    }

    pub fn save_now(&mut self, cx: &mut Context<Self>) {
        self.request_save(cx);
        cx.notify();
    }

    fn request_save(&mut self, cx: &mut Context<Self>) {
        // 官方发布文档永不落盘：既不能写坏安装包里的只读文件，
        // 也不能把内置权威正文另存到用户目录冒充官方版本；
        // 用户开启只读模式后同样禁止写入磁盘。
        if self.is_readonly() {
            return;
        }
        self.start_save(cx);
    }

    /// 锁定只读或重命名期间已经排队的保存仍须写完：这些正文是在锁定前
    /// 产生的，允许绕过只读拦截冲刷到磁盘。
    fn flush_pending_save(&mut self, cx: &mut Context<Self>) {
        if !self.save_again {
            return;
        }
        self.save_again = false;
        self.start_save(cx);
    }

    fn start_save(&mut self, cx: &mut Context<Self>) {
        if self.save_hold {
            self.save_again = true;
            return;
        }
        if self.saving {
            self.save_again = true;
            return;
        }
        let text = self.editor.read(cx).value().to_string();
        let revision = self.revision;
        let path = self.path.clone();
        let encoding = self.encoding;
        let bom = self.bom;
        let eol = self.eol;
        let root = self.notebook_root.clone();
        let rel_path = self.rel_path.clone();
        let name = self.notebook_name.clone();
        let autosave = self.autosave;
        let saved_revision = self.saved_revision.clone();
        self.saving = true;
        let receiver = crate::disk::submit(move || {
            let result = (|| -> Result<(usize, String)> {
                let bytes = doc::encode_text(&text, encoding, bom, eol)?;
                write_atomic(&path, &bytes)?;
                let hash = doc::sha256_hex(&bytes);
                if let Some(root) = &root {
                    let hint = doc::EncodingHint { encoding, bom, eol };
                    if let Err(err) = notebook::store_encoding_hint(root, &rel_path, hint) {
                        tracing::warn!(
                            path = %rel_path,
                            error = %err,
                            "写入编码记录失败"
                        );
                    }
                }
                let _ = mdwork_core::recovery::remove(&mdwork_core::paths::recovery_dir(), &path);
                saved_revision.fetch_max(revision, Ordering::Release);
                tracing::info!(
                    notebook = %name,
                    path = %rel_path,
                    bytes = bytes.len(),
                    encoding = encoding.label(),
                    autosave,
                    "保存笔记"
                );
                Ok((bytes.len(), hash))
            })();
            (revision, result)
        });
        cx.spawn(async move |this, cx| {
            if let Ok((saved, result)) = receiver.await {
                let _ = this.update(cx, |doc, cx| doc.finish_save(saved, result, cx));
            }
        })
        .detach();
    }

    fn finish_save(
        &mut self,
        revision: u64,
        result: Result<(usize, String)>,
        cx: &mut Context<Self>,
    ) {
        self.saving = false;
        match result {
            Ok((_bytes, hash)) => {
                self.base_hash = hash;
                self.error = None;
                self.conflict = None;
                let clean = self.revision == revision;
                if clean {
                    self.dirty = false;
                    self.sync_dirty_marker();
                }
                cx.emit(DocEvent::Saved { clean });
            }
            Err(err) => {
                let error = err.to_string();
                tracing::error!(
                    notebook = %self.notebook_name,
                    path = %self.rel_path,
                    error = %error,
                    "保存笔记失败"
                );
                self.error = Some(error.clone());
                cx.emit(DocEvent::SaveFailed { error });
            }
        }
        self.flush_pending_save(cx);
        cx.notify();
    }

    /// Replaces the buffer with the file contents. Undo history is dropped and
    /// no change event is emitted, so the doc stays clean.
    pub fn apply_disk(
        &mut self,
        decoded: DecodedDoc,
        hash: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 用户只读笔记仍可跟随磁盘内容刷新（只是禁止编辑和保存）；
        // 官方说明文档始终使用内置正文，不能被磁盘副本覆盖。
        if self.official.is_some() {
            return;
        }
        self.encoding = decoded.encoding;
        self.bom = decoded.bom;
        self.eol = decoded.eol;
        let text = decoded.text;
        self.editor
            .update(cx, |editor, cx| editor.set_value(text, window, cx));
        self.base_hash = hash;
        self.dirty = false;
        self.revision += 1;
        self.saved_revision
            .fetch_max(self.revision, Ordering::Release);
        self.error = None;
        self.conflict = None;
        self.sync_dirty_marker();
        self.persist_encoding();
        let path = self.path.clone();
        crate::disk::enqueue(move || {
            let _ = mdwork_core::recovery::remove(&mdwork_core::paths::recovery_dir(), &path);
        });
        cx.notify();
    }

    pub fn mark_conflict(&mut self, conflict: DiskConflict, cx: &mut Context<Self>) {
        if self.conflict != Some(conflict) {
            self.conflict = Some(conflict);
            cx.notify();
        }
    }

    pub fn keep_mine(&mut self, cx: &mut Context<Self>) {
        self.conflict = None;
        cx.notify();
    }

    /// Re-encodes the buffer with a different encoding/EOL and remembers the
    /// choice; the write itself happens on the disk thread.
    pub fn save_as_encoding(
        &mut self,
        encoding: TextEncoding,
        bom: bool,
        eol: Eol,
        cx: &mut Context<Self>,
    ) {
        if self.is_readonly() {
            return;
        }
        self.encoding = encoding;
        self.bom = bom;
        self.eol = eol;
        tracing::info!(
            path = %self.rel_path,
            encoding = encoding.label(),
            eol = eol.label(),
            bom,
            "另存为其他编码"
        );
        self.request_save(cx);
        cx.notify();
    }

    /// Swaps the whole buffer for `text`, e.g. when restoring a crash snapshot.
    /// The doc is left dirty so the user reviews and saves it explicitly.
    pub fn replace_all(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_readonly() {
            return;
        }
        self.editor
            .update(cx, |editor, cx| editor.set_value(text, window, cx));
        self.dirty = true;
        self.revision += 1;
        self.error = None;
        self.conflict = None;
        self.sync_dirty_marker();
        cx.notify();
    }

    pub fn set_autosave(&mut self, autosave: bool, cx: &mut Context<Self>) {
        if self.is_readonly() {
            self.autosave = false;
            return;
        }
        if self.autosave == autosave {
            return;
        }
        self.autosave = autosave;
        if autosave && self.dirty {
            self.schedule_autosave(cx);
        }
        cx.notify();
    }

    fn schedule_autosave(&mut self, cx: &mut Context<Self>) {
        if !self.autosave || self.save_scheduled {
            return;
        }
        self.save_scheduled = true;
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| {
            cx.background_executor().timer(AUTOSAVE_DELAY).await;
            let _ = weak.update(cx, |doc, cx| {
                doc.save_scheduled = false;
                if doc.dirty {
                    doc.save_now(cx);
                }
            });
        })
        .detach();
    }

    /// Writes a recovery snapshot after a quiet interval so a crash cannot
    /// lose more than [`SNAPSHOT_DELAY`] of typing.
    fn schedule_snapshot(&mut self, cx: &mut Context<Self>) {
        if self.snapshot_pending {
            return;
        }
        self.snapshot_pending = true;
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| {
            cx.background_executor().timer(SNAPSHOT_DELAY).await;
            let _ = weak.update(cx, |doc, cx| {
                doc.snapshot_pending = false;
                if !doc.dirty {
                    return;
                }
                let text = doc.editor.read(cx).value().to_string();
                let revision = doc.revision;
                let path = doc.path.clone();
                let rel_path = doc.rel_path.clone();
                let root = doc.notebook_root.clone();
                let name = (!doc.notebook_name.is_empty()).then(|| doc.notebook_name.clone());
                let base_hash = doc.base_hash.clone();
                let saved_revision = doc.saved_revision.clone();
                crate::disk::enqueue(move || {
                    if saved_revision.load(Ordering::Acquire) >= revision {
                        return;
                    }
                    if let Err(err) = mdwork_core::recovery::save(
                        &mdwork_core::paths::recovery_dir(),
                        &path,
                        &rel_path,
                        root.as_deref(),
                        name.as_deref(),
                        Some(&base_hash),
                        &text,
                    ) {
                        tracing::warn!(
                            path = %rel_path,
                            error = %err,
                            "写入崩溃恢复快照失败"
                        );
                    }
                });
            });
        })
        .detach();
    }
}

impl EventEmitter<DocEvent> for Doc {}

impl Drop for Doc {
    fn drop(&mut self) {
        if self.dirty
            && let Some(notebook_id) = self.notebook_id
        {
            self.registry.clear(notebook_id, &self.rel_path);
        }
    }
}

pub fn read_notebook_doc(
    notebook: &Notebook,
    rel_path: &str,
) -> Result<(PathBuf, DecodedDoc, String)> {
    let result = (|| {
        let path = notebook.note_path(rel_path)?;
        let bytes = std::fs::read(&path)?;
        let hash = doc::sha256_hex(&bytes);
        Ok((path, bytes, hash))
    })();
    match result {
        Ok((path, bytes, hash)) => {
            let decoded = doc::decode_with_hint(&bytes, notebook.encoding_hint(rel_path));
            tracing::info!(
                notebook = %notebook.display_name(),
                path = %rel_path,
                bytes = bytes.len(),
                encoding = decoded.encoding.label(),
                "打开笔记"
            );
            Ok((path, decoded, hash))
        }
        Err(err) => {
            tracing::warn!(
                notebook = %notebook.display_name(),
                path = %rel_path,
                error = %err,
                "打开笔记失败"
            );
            Err(err)
        }
    }
}

pub fn read_external_doc(path: &Path) -> Result<(DecodedDoc, String)> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "打开外部文件失败");
            return Err(err.into());
        }
    };
    let decoded = doc::decode(&bytes);
    tracing::info!(
        path = %path.display(),
        bytes = bytes.len(),
        encoding = decoded.encoding.label(),
        "打开外部文件"
    );
    let hash = doc::sha256_hex(&bytes);
    Ok((decoded, hash))
}

/// Description of a note the shell wants to show, resolved on a background
/// thread before the editor entity is created.
#[derive(Clone)]
pub enum OpenRequest {
    Notebook {
        notebook: Notebook,
        rel_path: String,
    },
    External {
        path: PathBuf,
    },
    /// 随包发布的官方说明文档。正文取自编译期内置副本，路径只作为标签身份。
    Official {
        kind: OfficialDocKind,
        path: PathBuf,
    },
}

impl OpenRequest {
    pub fn target_path(&self) -> Option<PathBuf> {
        match self {
            OpenRequest::Notebook { notebook, rel_path } => notebook.note_path(rel_path).ok(),
            OpenRequest::External { path } | OpenRequest::Official { path, .. } => {
                Some(path.clone())
            }
        }
    }

    pub fn label(&self) -> String {
        match self {
            OpenRequest::Notebook { rel_path, .. } => rel_path.clone(),
            OpenRequest::External { path } => path.display().to_string(),
            OpenRequest::Official { kind, .. } => kind.file_name().to_string(),
        }
    }

    pub fn read(&self) -> Result<(PathBuf, DecodedDoc, String)> {
        match self {
            OpenRequest::Notebook { notebook, rel_path } => read_notebook_doc(notebook, rel_path),
            OpenRequest::External { path } => {
                let (decoded, hash) = read_external_doc(path)?;
                Ok((path.clone(), decoded, hash))
            }
            OpenRequest::Official { kind, path } => {
                // 不读磁盘：安装目录里的文件只用于校验，展示与编辑缓冲区
                // 一律来自程序内置的权威正文。
                let bytes = kind.embedded().as_bytes();
                tracing::info!(
                    doc = kind.file_name(),
                    bytes = bytes.len(),
                    "打开官方发布文档（内置权威版本）"
                );
                Ok((path.clone(), doc::decode(bytes), doc::sha256_hex(bytes)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::OpenRequest;
    use crate::official_docs::OfficialDocKind;

    #[test]
    fn official_open_request_never_reads_the_disk_copy() {
        // 路径故意指向不存在的文件：如果实现改回读磁盘，这个测试会失败。
        let path = PathBuf::from("Z:/missing-official-docs/changelog.md");
        let request = OpenRequest::Official {
            kind: OfficialDocKind::Changelog,
            path: path.clone(),
        };
        assert_eq!(request.target_path(), Some(path.clone()));
        let (opened, decoded, hash) = request.read().expect("内置正文必须始终可读");
        assert_eq!(opened, path);
        // decode 会把 CRLF 统一成 LF，比较时做同样的归一化。
        let expected = OfficialDocKind::Changelog.embedded().replace("\r\n", "\n");
        assert_eq!(decoded.text.as_str(), expected);
        assert_eq!(hash, OfficialDocKind::Changelog.expected_sha256());
    }
}
