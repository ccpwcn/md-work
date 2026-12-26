use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::base::{
    ElementExt as _, FocusTrapElement as _, InteractiveElementExt as _, ScrollableMask,
    StyledExt as _,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{
    Editor, Escape as InputEscape, Input, InputEvent, InputState, Textarea, TextareaState,
};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Disableable as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use mdwork_core::archive::{self, Conflict, ConflictPolicy, ImportMode, ImportOptions, ImportPlan};
use mdwork_core::bookmarks::Bookmarks;
use mdwork_core::config::{
    AppConfig, BookmarkMarker, CursorPos, NotebookSession, PanelArrangement, PanelDock, PanelKind,
    RecentNoteRecord, Session, ThemePreference,
};
use mdwork_core::doc::{Eol, TextEncoding};
use mdwork_core::image::{self, ImageHost, ImageKind};
use mdwork_core::mcp_permissions::{ChildAggregate, GrantMode, NodeKey, PermLevel, PermissionTree};
use mdwork_core::notebook::{Entry, EntryKind, Notebook, TrashItem};
use mdwork_core::order::{self, TreeOrder, file_name, parent_rel, sibling_rank};
use mdwork_core::permissions::{self as perms, Scope, TokenRecord};
use mdwork_core::search::{self, SearchHit, SearchQuery};
use mdwork_core::text::{TextStats, text_stats};
use mdwork_core::theme_ext::ThemeWatcher;
use mdwork_core::workspace_registry::WorkspaceRegistry;
use mdwork_core::{FolderKind, Workspace};
use mdwork_export::{
    ExportEvent, ExportFormat, ExportJob, ExportOptions, ExportRequest, NotebookPrefs, PaperSize,
    TableWidth,
};
use mdwork_mcp::{AuditEntry, AuditLog, PermissionStore, TokenStore};
use mdwork_render::preview::{OutlineItem, PreviewIr};
use rust_i18n::t;
use uuid::Uuid;

use crate::doc::{DiskConflict, Doc, DocEvent, DocOrigin, OpenRequest};
use crate::official_docs::{OfficialDocAlert, OfficialDocKind};
use crate::{disk, preview, theme};

mod bookmarks;
mod documents;
mod editor_menu;
mod export;
mod files;
mod image_settings;
mod lifecycle;
mod mcp_settings;
mod notifications;
mod official_docs_ui;
mod palette;
mod panels;
mod previewer;
mod prompt;
mod recent_notes;
mod render;
mod searcher;
mod settings;
mod sidebar_tree;
mod theme_ext;
mod toolbar;
mod tree_drag;
mod update;
mod util;
mod window_place;
mod workspace;
mod zip;

use theme_ext::ThemeExtensionState;
use util::*;
pub(crate) use window_place::restore_window;

const PANEL_MIN_WIDTH: f32 = 240.0;
const PANEL_MAX_WIDTH: f32 = 560.0;
const PANEL_RAIL_WIDTH: f32 = 40.0;

/// Stable ids for the panels that own a Tab focus trap. The id doubles as the
/// element id registered with GPUI's focus-trap manager, so it must be unique.
pub(super) mod panel {
    pub const MAIN: &str = "main-panel";
    pub const EXPORT: &str = "export-panel";
    pub const ZIP: &str = "zip-panel";
    pub const SETTINGS: &str = "settings-panel";
    pub const IMAGE_CLEANUP: &str = "image-cleanup-panel";
    pub const RECOVERY: &str = "recovery-panel";
    pub const PROMPT: &str = "prompt-panel";
    pub const MOVE_PICKER: &str = "move-picker-panel";
    pub const WORKSPACE_CONFIRM: &str = "workspace-confirm-panel";
    pub const DELETE_CONFIRM: &str = "delete-confirm-panel";
    pub const PALETTE: &str = "palette-panel";
    pub const RECENT_NOTES: &str = "recent-notes-panel";
    pub const OFFICIAL_DOC: &str = "official-doc-panel";
}

/// 行/标签下标及其最近一次绘制区域，供拖拽命中测试使用。
type PaintedBounds = Arc<Mutex<Vec<(usize, Bounds<Pixels>)>>>;

struct NotebookEntry {
    notebook: Notebook,
    tree: Vec<Entry>,
    expanded: HashSet<String>,
    rows: Vec<TreeRow>,
    /// Saved sibling order. Parents missing from it keep the name sort.
    order: TreeOrder,
    /// Whether this notebook root is expanded in the unified sidebar tree.
    root_expanded: bool,
}

#[derive(Clone)]
struct TreeRow {
    rel_path: String,
    name: String,
    kind: EntryKind,
    depth: usize,
    expanded: bool,
    created: u64,
    modified: u64,
    note_count: usize,
}

/// Flat virtual-list row for the unified notebook tree (notebook roots + entries).
#[derive(Clone)]
enum SidebarRow {
    Notebook {
        id: Uuid,
        name: String,
        note_count: usize,
        expanded: bool,
    },
    Entry {
        notebook_id: Uuid,
        row: TreeRow,
    },
}

/// Where a newly created note or folder sits among its siblings.
#[derive(Clone, Debug)]
enum SiblingPlace {
    /// Last child of the chosen parent.
    End,
    /// Immediately after this sibling's notebook-relative path.
    After(String),
}

/// Plus button on a sidebar row.
#[derive(Clone, Debug)]
enum PlusCreate {
    /// New note at the end of `parent` (`None` is the notebook root).
    Child(Option<String>),
    /// New note immediately after this relative path.
    After(String),
}

/// Sidebar focus used as the create target for title-bar / shortcut「新建笔记」.
#[derive(Clone, PartialEq, Eq)]
enum TreeSelection {
    /// Notebook root (create notes at the top level).
    NotebookRoot(Uuid),
    /// A folder or note entry inside a notebook.
    Entry {
        notebook_id: Uuid,
        rel_path: String,
        kind: EntryKind,
    },
}

impl TreeSelection {
    fn notebook_id(&self) -> Uuid {
        match self {
            TreeSelection::NotebookRoot(id) => *id,
            TreeSelection::Entry { notebook_id, .. } => *notebook_id,
        }
    }

    /// Where「新建」lands for this selection.
    ///
    /// A notebook or folder receives a child at the end of its children. A note
    /// receives a sibling immediately after itself.
    fn create_target(&self) -> (Option<String>, SiblingPlace) {
        match self {
            TreeSelection::NotebookRoot(_) => (None, SiblingPlace::End),
            TreeSelection::Entry {
                rel_path,
                kind: EntryKind::Folder,
                ..
            } => (Some(rel_path.clone()), SiblingPlace::End),
            TreeSelection::Entry {
                rel_path,
                kind: EntryKind::Note,
                ..
            } => {
                let parent = parent_rel(rel_path);
                let parent = if parent.is_empty() {
                    None
                } else {
                    Some(parent.to_string())
                };
                (parent, SiblingPlace::After(rel_path.clone()))
            }
        }
    }

    fn matches_entry(&self, notebook_id: Uuid, rel_path: &str) -> bool {
        matches!(
            self,
            TreeSelection::Entry {
                notebook_id: id,
                rel_path: path,
                ..
            } if *id == notebook_id && path == rel_path
        )
    }
}

struct PreviewCache {
    doc: EntityId,
    revision: u64,
    ir: PreviewIr,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidePanel {
    Notes,
    Outline,
    Search,
    Bookmarks,
    Trash,
}

impl SidePanel {
    const ALL: [SidePanel; 5] = [
        SidePanel::Notes,
        SidePanel::Outline,
        SidePanel::Search,
        SidePanel::Bookmarks,
        SidePanel::Trash,
    ];

    fn kind(self) -> PanelKind {
        match self {
            SidePanel::Notes => PanelKind::Notes,
            SidePanel::Outline => PanelKind::Outline,
            SidePanel::Search => PanelKind::Search,
            SidePanel::Bookmarks => PanelKind::Bookmarks,
            SidePanel::Trash => PanelKind::Trash,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NoticeKind {
    Info,
    Success,
    Warning,
    Error,
}

struct NoticeItem {
    kind: NoticeKind,
    text: String,
    read: bool,
    created: std::time::Instant,
}

#[derive(Clone)]
struct Renaming {
    notebook_id: Uuid,
    rel_path: String,
    input: Entity<InputState>,
}

#[derive(Clone, PartialEq, Eq)]
enum SearchStatus {
    Idle,
    Running,
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchOption {
    Case,
    Regex,
    Filename,
}

struct ExportDialog {
    notebook_id: Option<Uuid>,
    notebook_root: PathBuf,
    notebook_name: String,
    note_rel: String,
    title: String,
    markdown: String,
    format: ExportFormat,
    options: ExportOptions,
    open_after_export: bool,
    header_input: Entity<InputState>,
    footer_input: Entity<InputState>,
    output_input: Entity<InputState>,
    job: Option<ExportJob>,
    /// Incremented every time export starts so stale async start tasks are ignored.
    generation: u64,
    busy: bool,
    confirm_overwrite: bool,
    stage: Option<String>,
    progress: Option<(usize, usize)>,
    warnings: Vec<String>,
    error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ZipDialogMode {
    Export,
    Import,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageHostMode {
    Local,
    PicGo,
    Http,
}

/// 本地 assets 清理的进度。扫描与删除都在后台线程执行。
#[derive(Clone, Copy, PartialEq, Eq)]
enum AssetCleanupPhase {
    Scanning,
    Ready,
    Cleaning,
}

struct AssetCleanupState {
    phase: AssetCleanupPhase,
    files: Vec<PathBuf>,
    bytes: u64,
    error: Option<String>,
    /// 二次确认弹窗；点击确认时会重新扫描一次再删除。
    confirm: bool,
}

impl Default for AssetCleanupState {
    fn default() -> Self {
        Self {
            phase: AssetCleanupPhase::Scanning,
            files: Vec::new(),
            bytes: 0,
            error: None,
            confirm: false,
        }
    }
}

struct ImageSettingsDialog {
    mode: ImageHostMode,
    picgo_endpoint: Entity<InputState>,
    http_endpoint: Entity<InputState>,
    http_field: Entity<InputState>,
    http_url_path: Entity<InputState>,
    http_headers: Entity<TextareaState>,
    error: Option<String>,
    /// 保存成功提示；保存后保留对话框，避免页面退回「加载中」无法再编辑。
    message: Option<String>,
    cleanup: AssetCleanupState,
}

/// 字体设置里正在给哪一栏选字体。
#[derive(Clone, Copy, PartialEq, Eq)]
enum FontPickerTarget {
    Ui,
    Note,
}

struct FontPicker {
    target: FontPickerTarget,
    query: Entity<InputState>,
}

struct ZipDialog {
    mode: ZipDialogMode,
    notebook_id: Option<Uuid>,
    notebook_name: String,
    workspace_root: PathBuf,
    path_input: Entity<InputState>,
    rename_input: Entity<InputState>,
    import_mode: ImportMode,
    policy: ConflictPolicy,
    choices: HashMap<String, ConflictPolicy>,
    plan: Option<ImportPlan>,
    plan_generation: u64,
    plan_loading: bool,
    plan_error: Option<String>,
    confirm_overwrite: bool,
    busy: bool,
    error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Workspace,
    Appearance,
    Panels,
    Images,
    Mcp,
    Windows,
    About,
}

struct SettingsDialog {
    tab: SettingsTab,
    /// 是否把设置面板放大到接近整个窗口。
    expanded: bool,
    /// 打开设置前的焦点，关闭时还回去，避免焦点悬空导致 Ctrl+E 等快捷键失灵。
    previous_focus: Option<FocusHandle>,
    workspace_name: Entity<InputState>,
    ui_font: Entity<InputState>,
    note_font: Entity<InputState>,
    ui_size: Entity<InputState>,
    note_size: Entity<InputState>,
    /// 已安装字体选择面板；`None` 表示收起。
    font_picker: Option<FontPicker>,
    /// 「关于」页里的许可协议全文是否展开。
    show_license: bool,
}

#[derive(Clone)]
enum PromptKind {
    OpenNotebook,
}

struct PromptDialog {
    kind: PromptKind,
    title: String,
    hint: String,
    input: Entity<InputState>,
    error: Option<String>,
}

/// Destination picker for "Move to…": notebooks + folders only.
struct MovePickerDialog {
    source_notebook_id: Uuid,
    source_rel: String,
    source_kind: EntryKind,
    /// `(notebook_id, folder_rel)` — `folder_rel` is `None` for the notebook root.
    selected: Option<(Uuid, Option<String>)>,
    root_expanded: HashSet<Uuid>,
    expanded: HashMap<Uuid, HashSet<String>>,
    error: Option<String>,
}

/// 笔记树剪贴板的操作类型。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClipboardAction {
    /// 粘贴时复制源条目。
    Copy,
    /// 粘贴时移动源条目，并清空剪贴板。
    Cut,
}

/// 笔记树复制、剪切与粘贴用的应用内剪贴板，不是系统剪贴板。
#[derive(Clone)]
struct TreeClipboard {
    notebook_id: Uuid,
    rel_path: String,
    action: ClipboardAction,
}

struct RecoveryDialog {
    entries: Vec<mdwork_core::recovery::Snapshot>,
}

/// Confirmation shown before opening a folder that is not empty and is not a
/// md-work workspace (requirement: default is "no", the user must opt in).
struct WorkspaceConfirm {
    path: PathBuf,
    kind: FolderKind,
}

enum DeleteConfirmKind {
    Trash { notebook_id: Uuid, rel_path: String },
    CloseExternal { id: EntityId },
}

struct DeleteConfirm {
    kind: DeleteConfirmKind,
    title: String,
}

/// In-progress tab drag reorder (custom drag; no OS copy cursor).
struct TabDrag {
    /// Index into `docs`.
    from: usize,
    pointer_x: f32,
    /// Visible-slot insert position (0..=visible.len()).
    insert_at: usize,
    started: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PaletteCommand {
    NewNote,
    NewFolder,
    NewNotebook,
    OpenNotebook,
    Save,
    TogglePreview,
    CloseTab,
    Settings,
    Search,
    Outline,
    Bookmarks,
    Trash,
    NotesPanel,
    ExportPdf,
    ExportPng,
    ExportWebp,
    ExportNotebookZip,
    ImportNotebookZip,
    MoveEntry,
    ThemeSystem,
    ThemeLight,
    ThemeDark,
    ToggleCodeWrap,
    ToggleAutosave,
    SaveAsUtf8,
    SaveAsGb18030,
    SaveAsWindows1252,
    SaveAsUtf16,
    SaveEolLf,
    SaveEolCrlf,
    OpenWorkspaceFolder,
    OpenLogFolder,
    RegisterFileAssoc,
    Rescan,
}

struct PaletteItem {
    label: String,
    hint: String,
    command: PaletteCommand,
}

struct Palette {
    input: Entity<InputState>,
    items: Vec<PaletteItem>,
    filtered: Vec<usize>,
    selected: usize,
}

/// Ctrl+E「最近笔记」面板的排序方式。
#[derive(Clone, Copy, PartialEq, Eq)]
enum RecentNotesSort {
    Viewed,
    Modified,
    Created,
}

/// 面板右侧的一行：笔记本内的笔记或文件夹。
struct RecentNoteRow {
    notebook: Uuid,
    path: String,
    label: String,
    is_folder: bool,
    /// (排序时间, 同秒内的记录顺序)；越大越靠前。
    stamp: (u64, u64),
}

struct RecentNotes {
    input: Entity<InputState>,
    /// 面板打开前的焦点，ESC / 点遮罩关闭后原样还回去；
    /// 编辑区会重新出现输入光标，Ctrl+E 也不会因焦点悬空而失效。
    previous_focus: Option<FocusHandle>,
    sort: RecentNotesSort,
    /// 排序/过滤后的全部行，单栏展示，标签为「笔记本/文件夹/笔记」全名。
    rows: Vec<RecentNoteRow>,
    selected: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum McpTab {
    Server,
    Tokens,
    Permissions,
    Audit,
}

/// 客户端接入片段的传输方式：GUI 起的是 HTTP 服务，stdio 只在命令行使用。
#[derive(Clone, Copy, PartialEq, Eq)]
enum SnippetKind {
    Http,
    Stdio,
}

struct McpSettingsDialog {
    tab: McpTab,
    enabled: bool,
    /// Whether the MCP server requires a valid token from every client.
    require_token: bool,
    port_input: Entity<InputState>,
    tokens: Vec<TokenRecord>,
    selected: Option<Uuid>,
    creating: bool,
    name_input: Entity<InputState>,
    allow_input: Entity<InputState>,
    deny_input: Entity<InputState>,
    scopes: Vec<Scope>,
    notebooks: HashSet<Uuid>,
    /// Plaintext token from the create/rotate call; shown until the dialog closes.
    secret: Option<String>,
    pending_rotate: bool,
    pending_revoke: bool,
    pending_delete: bool,
    audit: Vec<AuditEntry>,
    audit_error: Option<String>,
    /// 审计页当前页码（0 起），最多翻到第 10 页。
    audit_page: usize,
    /// 审计列表的滚动位置，供常驻滚动条与翻页归零共用。
    audit_scroll: ScrollHandle,
    /// 权限树编辑态：每次变更即时保存，仅对新 MCP 会话生效。
    perms: PermissionTree,
    /// 权限文件签名校验失败：已按全部隐藏处理，需重新授权重建签名。
    perms_tampered: bool,
    /// 权限树中已展开的节点（`NodeKey` 字符串），默认展开笔记本根。
    perms_expanded: HashSet<String>,
    perms_scroll: UniformListScrollHandle,
    /// 「服务」页接入片段当前展示的传输方式。
    snippet: SnippetKind,
    message: Option<String>,
    error: Option<String>,
}

pub struct AppShell {
    config: AppConfig,
    session: Session,
    workspace: Option<Workspace>,
    notebooks: Vec<NotebookEntry>,
    /// Merged notebook roots + entry rows for the Notes sidebar `uniform_list`.
    sidebar_rows: Vec<SidebarRow>,
    /// Row index whose trailing `…` dropdown is open (keeps hover actions visible).
    sidebar_row_menu: Option<usize>,
    /// Selected sidebar entry; title-bar「新建笔记」creates under this folder.
    tree_selection: Option<TreeSelection>,
    active_notebook: Option<Uuid>,
    docs: Vec<Entity<Doc>>,
    active_doc: Option<usize>,
    notices: Vec<NoticeItem>,
    notice_panel: bool,
    /// 通知浮层当前页（每页 20 条，0 为最新一页）。
    notice_page: usize,
    /// 通知浮层列表的滚动位置与常驻滚动条。
    notice_scroll: ScrollHandle,
    workspace_registry: WorkspaceRegistry,
    workspace_menu: bool,
    /// 标题栏「主题」下拉是否展开，与工作区 / 通知浮层互斥。
    theme_menu: bool,
    /// 标题栏主题列表的滚动位置，供常驻滚动条读取。
    theme_menu_scroll: ScrollHandle,
    /// Workspace roots that were missing on the last presence probe; the
    /// switcher must not hit the filesystem while rendering.
    missing_workspaces: HashSet<PathBuf>,
    pending: Arc<Mutex<Vec<String>>>,
    changed: Option<Arc<Mutex<Receiver<Vec<PathBuf>>>>>,
    /// Runtime state for `theme_extension.toml` + extension themes.
    theme_ext: ThemeExtensionState,
    /// 「设置 → 外观」主题列表的滚动位置：滚轮先翻主题，到边界才翻设置页。
    theme_list_scroll: ScrollHandle,
    /// Debounced batches from the theme directory watcher.
    theme_changed: Option<Arc<Mutex<Receiver<Vec<PathBuf>>>>>,
    /// Keeps the theme watcher alive; dropping it stops the watch.
    _theme_watcher: Option<ThemeWatcher>,
    window_handle: gpui_kit::AnyWindowHandle,
    tree_scroll: UniformListScrollHandle,
    outline_scroll: UniformListScrollHandle,
    search_scroll: UniformListScrollHandle,
    bookmark_scroll: UniformListScrollHandle,
    trash_scroll: UniformListScrollHandle,
    tree_drag: Option<tree_drag::TreeDrag>,
    /// Sidebar row indexes and their latest painted bounds, for drag hit-testing.
    tree_bounds: PaintedBounds,
    /// A finished drag must not also activate the row under the pointer.
    tree_click_suppressed: bool,
    /// 记录一次箭头切换的 `(笔记本 id、文件夹相对路径、时间)`，
    /// 避免同一次手势随后的行点击把展开状态立刻翻回去。
    tree_toggle_guard: Option<(Uuid, Option<String>, Instant)>,
    tab_scroll: ScrollHandle,
    tab_drag: Option<TabDrag>,
    /// Doc indices and their latest painted bounds for tab hit-testing.
    tab_bounds: PaintedBounds,
    delete_confirm: Option<DeleteConfirm>,
    /// Briefly highlight this notebook entry after reveal/scroll.
    flash_rel: Option<(Uuid, String)>,
    preview_cache: Option<PreviewCache>,
    /// 预览正文内容层实体。文档内容/配置不变时它由 `Entity::cached`
    /// 整段缓存、跳过重绘，选区变化只会重绘独立的覆盖层。
    preview_view: Option<Entity<crate::preview::MarkdownPreview>>,
    /// 预览选区覆盖层实体：订阅窗口选区变化，只在自身被通知时重绘。
    selection_overlay: Option<Entity<crate::preview_selection::SelectionOverlay>>,
    /// 正文与覆盖层共享的选区帧数据（runs / 投影结果）。
    preview_frame: Option<crate::preview_selection::SharedPreviewSelection>,
    /// 预览区的焦点句柄：GPUI 的按键动作只会沿焦点链分发，
    /// 预览态必须有一个已挂载的焦点目标，Ctrl+C 才能到达复制 handler。
    preview_focus: FocusHandle,
    /// Each visible panel owns a stable focus handle. `focus_trap` uses it to
    /// confine Tab navigation to that panel instead of leaking into the main UI.
    panel_focus: HashMap<&'static str, FocusHandle>,
    /// 创建 `preview_view` 时使用的渲染配置，用于在设置变化时重建它。
    preview_render_config: Option<(bool, String, f32)>,
    /// 状态栏全文统计的缓存，键为 `(文档实体、文本修订号)`。
    /// 预览时每次窗口重绘都会执行 `AppShell::render`，避免重复扫描全文。
    status_stats: Option<(EntityId, u64, TextStats)>,
    math: HashMap<u64, Option<PathBuf>>,
    math_pending: HashSet<u64>,
    image_paths: HashMap<u64, Option<preview::PreviewImage>>,
    images_pending: HashSet<u64>,
    /// Active panel of the left sidebar (only panels docked left are shown).
    left_panel: SidePanel,
    /// Whether the left sidebar is collapsed to its panel button rail.
    left_panel_collapsed: bool,
    /// Active panel of the right sidebar (only panels docked right are shown).
    right_panel: SidePanel,
    /// Whether the right sidebar is collapsed to its panel button rail.
    right_panel_collapsed: bool,
    /// (dock being dragged, mouse x at drag start, that dock's width at drag start)
    panel_resize: Option<(PanelDock, f32, f32)>,
    /// 大纲用 `Arc` 持有：面板每次窗口重绘只需克隆指针，
    /// 不必复制全部标题。
    outline: Arc<Vec<OutlineItem>>,
    outline_cache: Option<(EntityId, u64)>,
    /// 当前内容对应的大纲标题下标：编辑态随光标、预览态随滚动更新，
    /// 变化时高亮并把大纲滚动到该标题。
    active_outline: Option<usize>,
    bookmarks: Bookmarks,
    bookmarks_notebook: Option<Uuid>,
    bookmarks_loading: Option<Uuid>,
    /// 每个笔记本中「整篇笔记被收藏」的路径，供笔记树标记使用。
    /// 树会同时展开多个笔记本，因此不能只依赖活动笔记本的 `bookmarks`。
    bookmark_marks: Arc<HashMap<Uuid, HashSet<String>>>,
    bookmark_marks_loading: HashSet<Uuid>,
    search_input: Entity<InputState>,
    search_status: SearchStatus,
    search_results: Vec<SearchHit>,
    search_all: bool,
    search_case: bool,
    search_regex: bool,
    search_filename: bool,
    search_cancel: Arc<AtomicBool>,
    search_generation: u64,
    renaming: Option<Renaming>,
    renaming_notebook: Option<(Uuid, Entity<InputState>)>,
    trash: Vec<TrashItem>,
    trash_notebook: Option<Uuid>,
    export: Option<ExportDialog>,
    zip: Option<ZipDialog>,
    image_settings: Option<ImageSettingsDialog>,
    /// 每次发起 assets 扫描/清理都递增，丢弃过期任务的回调。
    asset_cleanup_generation: u64,
    /// 本机已安装字体；首次打开字体选择面板时异步枚举一次并缓存。
    installed_fonts: Option<Arc<Vec<String>>>,
    fonts_loading: bool,
    font_list_scroll: UniformListScrollHandle,
    mcp_settings: Option<McpSettingsDialog>,
    /// GitHub Release 版本检查与安装版自更新状态。
    update: update::UpdateState,
    update_generation: u64,
    update_cancel: Arc<AtomicBool>,
    settings: Option<SettingsDialog>,
    prompt: Option<PromptDialog>,
    move_picker: Option<MovePickerDialog>,
    tree_clipboard: Option<TreeClipboard>,
    workspace_confirm: Option<WorkspaceConfirm>,
    palette: Option<Palette>,
    recent_notes: Option<RecentNotes>,
    recovery: Option<RecoveryDialog>,
    scan_issues: Vec<String>,
    dirty: crate::dirty::DirtyRegistry,
    mcp: crate::mcp_server::McpHttp,
    mcp_live: bool,
    /// MCP 子进程启停被挪到后台线程；用序号丢弃过期的回调结果。
    mcp_generation: u64,
    selection_sig: Option<(usize, usize)>,
    initializing: bool,
    reload_generation: u64,
    entries_generation: u64,
    /// A tree scan arrived while an in-place rename was open. Run it after
    /// the field closes so the refresh cannot dismiss the input.
    entries_reload_deferred: bool,
    /// Creates in flight. A reload during this window can paint the new row
    /// at the end of its level before its sibling order is saved.
    create_hold: u32,
    trash_generation: u64,
    switch_generation: u64,
    /// Bumps on each placement change so a slower save does not overwrite a newer one.
    window_save_generation: u64,
    opening: HashSet<PathBuf>,
    pending_close: HashSet<EntityId>,
    /// 已从标签栏移除、但最后一次保存仍在进行中的标签页。
    /// 持有实体句柄，保证 `DocEvent` 订阅触发前实体不被释放，
    /// 也让 `try_complete_delete` 仍把它们视为「打开中」。
    closing_docs: HashMap<EntityId, Entity<Doc>>,
    pending_delete: Option<(Uuid, String)>,
    pending_jump: Option<(PathBuf, u32)>,
    pending_recovery: Option<mdwork_core::recovery::Snapshot>,
    /// Paths (CLI single-instance forwards) that arrived before the first
    /// workspace scan finished.
    deferred_paths: Vec<String>,
    pending_extra_paths: Vec<String>,
    pending_startup_path: Option<String>,
    startup_first_run: bool,
    pending_welcome: Option<(Uuid, String)>,
    /// 安装新版本后第一次启动，自动打开随包的《欢迎使用墨笺.md》。
    pending_welcome_doc: bool,
    /// 当前版本更新说明尚未被用户关闭：启动末尾自动以只读预览打开。
    pending_changelog: bool,
    /// 打开笔记后让当前文档（编辑区或预览根）获得焦点。
    pending_editor_focus: bool,
    /// 异步打开尚未落地、但落地后应获得焦点的笔记路径。
    focus_on_open_path: Option<PathBuf>,
    /// 启动时的多个异步打开任务可能后到的把 changelog 挤到后台；
    /// 等所有打开任务结束后再把它设为活动标签。
    pending_official_focus: Option<OfficialDocKind>,
    /// 官方说明文档校验失败时待展示的弹窗（逐个显示）。
    official_doc_alerts: Vec<OfficialDocAlert>,
    /// 同一份文档本进程内只提醒一次，避免打开标签时反复弹窗。
    official_doc_warned: HashSet<OfficialDocKind>,
    /// CLI executable resolved once at startup; rendering and exporting must
    /// not stat the filesystem.
    cli: Result<PathBuf, String>,
    _watcher: Option<mdwork_core::watch::WorkspaceWatcher>,
    _appearance_subscription: Option<Subscription>,
}

/// Everything that must be read before the first frame. Built in `main` before
/// the event loop starts, so the window appears with the right theme and does
/// not scan the workspace while the UI is already responding.
pub struct Startup {
    config: AppConfig,
    registry: WorkspaceRegistry,
    root: PathBuf,
    root_exists: bool,
    session: Session,
    notices: Vec<(NoticeKind, String)>,
    config_existed: bool,
    cli: Result<PathBuf, String>,
    official_doc_alerts: Vec<OfficialDocAlert>,
}

impl Startup {
    pub(crate) fn window_placement(&self) -> Option<mdwork_core::config::WindowPlacement> {
        self.config.window
    }

    pub fn load() -> Self {
        let config_existed = mdwork_core::paths::config_path().is_file();
        let mut config = AppConfig::load_or_default();
        if config.workspace_root.trim().is_empty()
            && let Some(root) = crate::install_hint::first_run_workspace()
        {
            config.workspace_root = root;
        }
        config.panel_width = if config.panel_width.is_finite() {
            config.panel_width.clamp(PANEL_MIN_WIDTH, PANEL_MAX_WIDTH)
        } else {
            300.0
        };
        for dock in [PanelDock::Left, PanelDock::Right] {
            let width = config.width_for_dock(dock);
            if width > 0.0 {
                config.set_width_for_dock(
                    dock,
                    if width.is_finite() {
                        width.clamp(PANEL_MIN_WIDTH, PANEL_MAX_WIDTH)
                    } else {
                        0.0
                    },
                );
            }
        }
        rust_i18n::set_locale(&config.language);

        let registry = WorkspaceRegistry::load();
        let registry_existed = mdwork_core::paths::workspaces_path().is_file();
        let configured = config
            .resolve_workspace_root()
            .unwrap_or_else(|_| PathBuf::from("md-work"));
        let mut notices = Vec::new();
        let root = match registry.active_path() {
            Some(active) if active.is_dir() => active,
            Some(active) => {
                notices.push((
                    NoticeKind::Warning,
                    format!(
                        "上次使用的工作区已不可用：{}，已回到默认位置",
                        active.display()
                    ),
                ));
                configured
            }
            None => configured,
        };
        let root_exists = root.exists();
        let session = load_workspace_session(&root, !registry_existed);
        let cli = cli_path();
        if let Some(summary) = config.issue_summary() {
            notices.push((NoticeKind::Warning, summary));
        }
        // 安装目录 / exe 同目录里的官方说明文档若被改动，启动时就提醒；
        // 开发态没有随包文件，check_deployed_docs 会自动跳过缺文件的情况。
        let official_doc_alerts = crate::official_docs::check_deployed_docs();
        Self {
            config,
            registry,
            root,
            root_exists,
            session,
            notices,
            config_existed,
            cli,
            official_doc_alerts,
        }
    }

    /// Uploads pending crash records once, off the UI thread.
    pub fn report_crashes(&self) {
        let config = self.config.crash_report.clone();
        std::thread::spawn(move || {
            let summary = mdwork_core::crash::report_pending(&config);
            tracing::info!(
                reported = summary.reported,
                failed = summary.failed,
                skipped = %summary.skipped,
                "崩溃日志上报"
            );
        });
    }
}

/// Result of the first background workspace scan.
struct Initialized {
    root: PathBuf,
    workspace: Option<Workspace>,
    failures: Vec<(NoticeKind, String)>,
    entries: Vec<NotebookEntry>,
    issues: Vec<String>,
    snapshots: Vec<mdwork_core::recovery::Snapshot>,
}

struct Switched {
    root: PathBuf,
    workspace: Option<Workspace>,
    failures: Vec<(NoticeKind, String)>,
    entries: Vec<NotebookEntry>,
    issues: Vec<String>,
    session: Session,
}

/// Outcome of re-reading a file that changed on disk.
enum DiskRead {
    Missing,
    Skip,
    Changed(mdwork_core::doc::DecodedDoc, String),
}

impl AppShell {
    /// Handle backing a panel's focus trap. Stable for the lifetime of the shell.
    pub(super) fn panel_focus(&self, id: &'static str) -> FocusHandle {
        self.panel_focus[id].clone()
    }

    /// Drop transient drag/click state that can survive a lost mouse-up (for
    /// example when the pointer is released outside the window) or a focus
    /// change. Such leftovers keep a drag listener mounted and make normal
    /// clicks appear to do nothing. Returns true when anything was cleared.
    pub(super) fn recover_stuck_input(&mut self, cx: &mut Context<Self>) -> bool {
        let panel_resize = self.panel_resize.take().is_some();
        let tab_drag = self.tab_drag.take().is_some();
        let tree_drag = self.tree_drag.take().is_some();
        let click_suppressed = std::mem::take(&mut self.tree_click_suppressed);
        let recovered = panel_resize || tab_drag || tree_drag || click_suppressed;
        if recovered {
            tracing::info!(
                panel_resize,
                tab_drag,
                tree_drag,
                click_suppressed,
                "已清除滞留的拖拽/点击状态"
            );
            cx.notify();
        }
        recovered
    }

    /// Put keyboard focus inside a panel when it opens. Without this, Tab would
    /// follow the still-focused main UI even though the panel is on screen.
    pub(super) fn focus_panel(&self, id: &'static str, window: &mut Window, cx: &mut App) {
        self.panel_focus[id].focus(window, cx);
    }

    /// 编辑/预览模式保存在每个 `Doc` 上，切换标签页时
    /// 模式随标签一起切换，而不是共用一个窗口级标志。
    pub(super) fn is_preview_mode(&self, cx: &App) -> bool {
        self.active_doc_entity()
            .is_some_and(|doc| doc.read(cx).preview_mode)
    }

    /// 箭头的鼠标按下与行点击属于同一次指针手势，
    /// 记录本次切换，避免行点击立刻把它撤销。
    fn mark_tree_toggle(&mut self, notebook_id: Uuid, folder: Option<&str>) {
        self.tree_toggle_guard = Some((notebook_id, folder.map(str::to_string), Instant::now()));
    }

    /// 箭头按下时记录了手势。抬起时无论鼠标下面变成了哪一行，
    /// 这次点击都只属于那次展开/收起：不能让重新布局后的另一行
    /// 再执行一次动作（例如把刚展开的节点立刻翻回去）。
    fn take_tree_toggle(&mut self, _notebook_id: Uuid, _folder: Option<&str>) -> bool {
        let Some((_, _, at)) = self.tree_toggle_guard.take() else {
            return false;
        };
        tree_gesture_fresh(at, Instant::now())
    }

    pub(super) fn tree_gesture_active(&self) -> bool {
        self.tree_toggle_guard.is_some()
    }

    /// 新的一次行按下意味着上一次箭头手势已经结束。
    pub(super) fn clear_tree_toggle_guard(&mut self) {
        self.tree_toggle_guard = None;
    }

    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        pending: Arc<Mutex<Vec<String>>>,
        initial_path: Option<String>,
        startup: Startup,
    ) -> Self {
        let Startup {
            mut config,
            registry,
            root,
            root_exists,
            session,
            notices: startup_notices,
            config_existed,
            cli,
            official_doc_alerts,
        } = startup;

        let pending_changelog = config.shown_changelog_version != mdwork_core::version();
        // 每次安装新版本后第一次启动都展示一次随包的欢迎文档；
        // 全新安装时配置文件还不存在，这个字段也是空串。
        let pending_welcome_doc = config.shown_welcome_version != mdwork_core::version();
        let official_doc_warned = official_doc_alerts
            .iter()
            .map(|alert| alert.kind)
            .collect::<HashSet<_>>();

        // Load `theme_extension.toml` and all extension themes before the first
        // paint, so the configured theme is already active when the window shows.
        let mut theme_ext = ThemeExtensionState::load(config.theme);
        config.theme =
            theme_ext::preference_for_active(&theme_ext.config.active, &theme_ext.themes);
        let startup_notices: Vec<(NoticeKind, String)> = startup_notices
            .into_iter()
            .chain(theme_ext.take_notices())
            .collect();
        let extension = theme_ext.active_definition();
        theme::apply(&config, extension.as_ref(), Some(window), cx);

        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("search.placeholder").to_string())
                .clean_on_escape()
        });

        let mcp_port = config.mcp_port;
        let mcp_enabled = config.mcp_http;
        let mcp_require_token = config.mcp_require_token;

        let mut this = Self {
            config,
            session,
            workspace: None,
            notebooks: Vec::new(),
            sidebar_rows: Vec::new(),
            sidebar_row_menu: None,
            tree_selection: None,
            active_notebook: None,
            docs: Vec::new(),
            active_doc: None,
            notices: startup_notices
                .into_iter()
                .map(|(kind, text)| NoticeItem {
                    kind,
                    text,
                    read: false,
                    created: Instant::now(),
                })
                .collect(),
            notice_panel: false,
            notice_page: 0,
            notice_scroll: ScrollHandle::new(),
            workspace_registry: registry,
            workspace_menu: false,
            theme_menu: false,
            theme_menu_scroll: ScrollHandle::new(),
            missing_workspaces: HashSet::new(),
            pending,
            changed: None,
            theme_ext,
            theme_list_scroll: ScrollHandle::new(),
            theme_changed: None,
            _theme_watcher: None,
            window_handle: window.window_handle(),
            tree_scroll: UniformListScrollHandle::new(),
            outline_scroll: UniformListScrollHandle::new(),
            search_scroll: UniformListScrollHandle::new(),
            bookmark_scroll: UniformListScrollHandle::new(),
            trash_scroll: UniformListScrollHandle::new(),
            tree_drag: None,
            tree_bounds: Arc::new(Mutex::new(Vec::new())),
            tree_click_suppressed: false,
            tree_toggle_guard: None,
            tab_scroll: ScrollHandle::new(),
            tab_drag: None,
            tab_bounds: Arc::new(Mutex::new(Vec::new())),
            delete_confirm: None,
            flash_rel: None,
            preview_cache: None,
            preview_view: None,
            selection_overlay: None,
            preview_frame: None,
            preview_focus: cx.focus_handle(),
            panel_focus: [
                panel::MAIN,
                panel::EXPORT,
                panel::ZIP,
                panel::SETTINGS,
                panel::IMAGE_CLEANUP,
                panel::RECOVERY,
                panel::PROMPT,
                panel::MOVE_PICKER,
                panel::WORKSPACE_CONFIRM,
                panel::DELETE_CONFIRM,
                panel::PALETTE,
                panel::RECENT_NOTES,
                panel::OFFICIAL_DOC,
            ]
            .into_iter()
            .map(|id| (id, cx.focus_handle()))
            .collect(),
            preview_render_config: None,
            status_stats: None,
            math: HashMap::new(),
            math_pending: HashSet::new(),
            image_paths: HashMap::new(),
            images_pending: HashSet::new(),
            left_panel: SidePanel::Notes,
            left_panel_collapsed: false,
            right_panel: SidePanel::Notes,
            right_panel_collapsed: false,
            panel_resize: None,
            outline: Arc::default(),
            outline_cache: None,
            active_outline: None,
            bookmarks: Bookmarks::default(),
            bookmarks_notebook: None,
            bookmarks_loading: None,
            bookmark_marks: Arc::new(HashMap::new()),
            bookmark_marks_loading: HashSet::new(),
            search_input,
            search_status: SearchStatus::Idle,
            search_results: Vec::new(),
            search_all: true,
            search_case: false,
            search_regex: false,
            search_filename: false,
            search_cancel: Arc::new(AtomicBool::new(false)),
            search_generation: 0,
            renaming: None,
            renaming_notebook: None,
            trash: Vec::new(),
            trash_notebook: None,
            export: None,
            zip: None,
            image_settings: None,
            asset_cleanup_generation: 0,
            installed_fonts: None,
            fonts_loading: false,
            font_list_scroll: UniformListScrollHandle::new(),
            mcp_settings: None,
            update: update::UpdateState::new(),
            update_generation: 0,
            update_cancel: Arc::new(AtomicBool::new(false)),
            settings: None,
            prompt: None,
            move_picker: None,
            tree_clipboard: None,
            workspace_confirm: None,
            palette: None,
            recent_notes: None,
            recovery: None,
            scan_issues: Vec::new(),
            dirty: crate::dirty::DirtyRegistry::new(),
            mcp: crate::mcp_server::McpHttp::new(mcp_port),
            mcp_live: false,
            mcp_generation: 0,
            selection_sig: None,
            initializing: true,
            reload_generation: 0,
            entries_generation: 0,
            entries_reload_deferred: false,
            create_hold: 0,
            trash_generation: 0,
            switch_generation: 0,
            window_save_generation: 0,
            opening: HashSet::new(),
            pending_close: HashSet::new(),
            closing_docs: HashMap::new(),
            pending_delete: None,
            pending_jump: None,
            pending_recovery: None,
            deferred_paths: Vec::new(),
            pending_extra_paths: Vec::new(),
            pending_startup_path: initial_path,
            startup_first_run: !root_exists,
            pending_welcome: None,
            pending_welcome_doc,
            pending_changelog,
            pending_editor_focus: false,
            focus_on_open_path: None,
            pending_official_focus: None,
            official_doc_alerts,
            official_doc_warned,
            cli,
            _watcher: None,
            _appearance_subscription: None,
        };

        // Always materialise config/runtime.toml on first run so later installer
        // upgrades never rely on, or overwrite, the first-run registry hint.
        let root_text = root.display().to_string();
        if !config_existed || this.config.workspace_root != root_text {
            this.config.set_workspace_root(&root);
            this.save_config(cx);
        }

        cx.subscribe(&this.search_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.schedule_search(cx);
            }
        })
        .detach();

        // A pointer gesture that ends outside the window never delivers its
        // mouse-up to GPUI. Clear any drag state when focus returns to the main
        // panel so the leftover listeners cannot swallow subsequent clicks.
        let main_focus = this.panel_focus(panel::MAIN);
        cx.on_focus_in(&main_focus, window, |this, _window, cx| {
            this.recover_stuck_input(cx);
        })
        .detach();

        this.start_initialization(root, root_exists, cx);
        this.start_theme_watcher(cx);
        this.spawn_poller(cx);
        this.auto_check_update(cx);

        if mcp_enabled {
            this.mcp_live = this.mcp.start(
                mcp_port,
                this.current_workspace_root().as_deref(),
                mcp_require_token,
            );
        }

        let weak = cx.entity().downgrade();
        this._appearance_subscription =
            Some(window.observe_window_appearance(move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    // Only "follow system" tracks the OS appearance. An
                    // extension theme pins its own light/dark mode.
                    if this.theme_ext.config.active == mdwork_core::theme_ext::ActiveTheme::System {
                        theme::apply(&this.config, None, Some(window), cx);
                    }
                });
            }));

        cx.observe_window_bounds(window, |this, window, cx| {
            this.remember_window_placement(window, cx);
        })
        .detach();

        let weak = cx.entity().downgrade();
        cx.on_window_closed(move |app, _| {
            if let Some(this) = weak.upgrade() {
                this.update(app, |this, cx| {
                    this.persist_session(cx);
                    this.save_config(cx);
                });
            }
        })
        .detach();

        this
    }
}

impl Render for AppShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self
            .active_doc_entity()
            .map(|doc| doc.read(cx).title())
            .unwrap_or_default();
        let app_name = t!("app.name");
        if title.is_empty() {
            window.set_window_title(&app_name);
        } else {
            window.set_window_title(&format!("{app_name} — {title}"));
        }

        self.ensure_bookmarks(cx);
        if self.config.bookmark_marker != BookmarkMarker::None {
            self.ensure_bookmark_marks(cx);
        }
        // 笔记打开/切换/预览模式切换后把焦点交给当前文档；放在 render
        // 里能保证这一帧的元素树已经注册对应的 focus handle。
        if self.pending_editor_focus {
            self.pending_editor_focus = false;
            self.focus_active_editor(window, cx);
        }
        let has_left = !self.panels_in_dock(PanelDock::Left).is_empty();
        let has_right = !self.panels_in_dock(PanelDock::Right).is_empty();
        let left_expanded = has_left && !self.left_panel_collapsed;
        let right_expanded = has_right && !self.right_panel_collapsed;
        // The workspace-path footer lives on the expanded left sidebar, or on
        // the right one when the left is absent/collapsed, so it is never shown twice.
        let left_sidebar = if left_expanded {
            self.render_dock(PanelDock::Left, true, cx)
        } else if self.left_panel_collapsed {
            self.render_dock(PanelDock::Left, false, cx)
        } else {
            None
        };
        let right_sidebar = if has_right {
            self.render_dock(PanelDock::Right, !left_expanded, cx)
        } else {
            None
        };
        let editor = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .v_flex()
            .child(self.render_tabs(cx))
            .children(self.render_doc_toolbar(cx))
            .children(self.render_conflict(cx))
            .child(div().flex_1().min_h_0().child(self.render_editor(cx)))
            .into_any_element();
        let mut main = div().flex_1().min_h_0().flex();
        if let Some(sidebar) = left_sidebar {
            main = main.child(sidebar);
            if left_expanded {
                main = main.child(self.render_panel_handle(PanelDock::Left, cx));
            }
        }
        main = main.child(editor);
        if let Some(sidebar) = right_sidebar {
            if right_expanded {
                main = main.child(self.render_panel_handle(PanelDock::Right, cx));
            }
            main = main.child(sidebar);
        }

        let mut root = div()
            .v_flex()
            .relative()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            // Input Escape propagates when clean_on_escape is off; cancel
            // in-place rename / notebook rename instead of leaving focus stuck.
            .on_action(cx.listener(|this, _: &InputEscape, window, cx| {
                if this.recover_stuck_input(cx) {
                    return;
                }
                if this.recent_notes.is_some() {
                    this.close_recent_notes(window, cx);
                } else if this.move_picker.is_some() {
                    this.close_move_picker(cx);
                } else if this.renaming.is_some() {
                    this.cancel_rename(cx);
                } else if this.renaming_notebook.is_some() {
                    this.cancel_notebook_rename(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &crate::RecoverUi, _window, cx| {
                this.recover_stuck_input(cx);
            }))
            .on_action(cx.listener(|this, _: &crate::SaveDoc, _window, cx| {
                if this.palette.is_some() || this.prompt.is_some() || this.move_picker.is_some() {
                    return;
                }
                this.save_active(cx)
            }))
            .on_action(cx.listener(|this, _: &crate::FindInNote, window, cx| {
                if this.palette.is_some() || this.prompt.is_some() || this.move_picker.is_some() {
                    return;
                }
                this.open_editor_search(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::ReplaceInNote, window, cx| {
                if this.palette.is_some() || this.prompt.is_some() || this.move_picker.is_some() {
                    return;
                }
                this.open_editor_search(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::TogglePreview, window, cx| {
                if this.palette.is_some() || this.prompt.is_some() || this.move_picker.is_some() {
                    return;
                }
                this.toggle_preview(window, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::OpenPalette, window, cx| {
                if this.palette.is_some() {
                    this.close_palette(cx);
                    return;
                }
                this.open_palette(window, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::OpenRecentNotes, window, cx| {
                if this.palette.is_some() || this.prompt.is_some() || this.move_picker.is_some() {
                    return;
                }
                if this.recent_notes.is_some() {
                    this.close_recent_notes(window, cx);
                    return;
                }
                this.open_recent_notes(window, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::NewNote, window, cx| {
                if this.palette.is_some() || this.prompt.is_some() {
                    return;
                }
                this.new_note(window, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::ToggleBold, window, cx| {
                if this.palette.is_some() || this.prompt.is_some() {
                    return;
                }
                this.wrap_selection("**", "**", window, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::ToggleItalic, window, cx| {
                if this.palette.is_some() || this.prompt.is_some() {
                    return;
                }
                this.wrap_selection("*", "*", window, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::InsertLink, window, cx| {
                if this.palette.is_some() || this.prompt.is_some() {
                    return;
                }
                this.wrap_selection("[", "]()", window, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::PastePlain, window, cx| {
                if this.palette.is_some() || this.prompt.is_some() || this.is_preview_mode(cx) {
                    return;
                }
                let Some(doc) = this.active_doc_entity().cloned() else {
                    return;
                };
                if doc.read(cx).is_readonly() {
                    let official = doc.read(cx).official.is_some();
                    this.warn_doc_readonly(official, cx);
                    return;
                }
                let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
                    return;
                };
                if text.is_empty() {
                    return;
                }
                doc.update(cx, |doc, cx| doc.insert_text(&text, window, cx));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::CopyPreview, window, cx| {
                // 编辑态（以及弹窗输入框）继续使用平台默认复制；
                // 这里只接管预览区的选区，且只复制纯文本。
                if this.palette.is_some()
                    || this.prompt.is_some()
                    || this.move_picker.is_some()
                    || !this.is_preview_mode(cx)
                {
                    cx.propagate();
                    return;
                }
                this.copy_preview_selection_shortcut(window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &gpui_kit::base::actions::SelectPageUp, window, cx| {
                    this.select_page(false, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &gpui_kit::base::actions::SelectPageDown, window, cx| {
                    this.select_page(true, window, cx);
                }),
            )
            .child(gpui_kit::component::TitleBar::new().child(self.render_title(cx)))
            .child(main)
            .child(self.render_status(cx));

        if self.panel_resize.is_some() {
            root = root.child(self.render_panel_resize_listeners(cx));
        }
        if self.tab_drag.is_some() {
            root = root.child(self.render_tab_drag_listeners(cx));
        }
        if self.tree_drag.is_some() {
            root = root.child(self.render_tree_drag_listeners(cx));
        }

        if self.export.is_some() {
            root = root.child(self.render_export_dialog(cx));
        }
        if self.zip.is_some() {
            root = root.child(self.render_zip_dialog(cx));
        }
        if self.settings.is_some() {
            root = root.child(self.render_settings(cx));
        }
        // 清理确认框盖在设置面板之上；设置关闭时它随对话框一起消失。
        if self
            .image_settings
            .as_ref()
            .is_some_and(|dialog| dialog.cleanup.confirm)
        {
            root = root.child(self.render_image_cleanup_confirm(cx));
        }
        if self.recovery.is_some() {
            root = root.child(self.render_recovery(cx));
        }
        if self.prompt.is_some() {
            root = root.child(self.render_prompt(cx));
        }
        if self.move_picker.is_some() {
            root = root.child(self.render_move_picker(cx));
        }
        if self.workspace_confirm.is_some() {
            root = root.child(self.render_workspace_confirm(cx));
        }
        if self.delete_confirm.is_some() {
            root = root.child(self.render_delete_confirm(cx));
        }
        if self.palette.is_some() {
            root = root.child(self.render_palette(cx));
        }
        if self.recent_notes.is_some() {
            root = root.child(self.render_recent_notes(cx));
        }
        // 校验弹窗放在最上层：即使设置面板或恢复对话框同时打开也能看到。
        if !self.official_doc_alerts.is_empty() {
            root = root.child(self.render_official_doc_alert(cx));
        }
        // The whole main UI is one panel; confine Tab to it when no overlay
        // holds focus. Overlays register their own, nested focus traps.
        let main_focus = self.panel_focus(panel::MAIN);
        root.focus_trap(panel::MAIN, &main_focus).into_any_element()
    }
}

pub(crate) fn cli_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    let dir = exe
        .parent()
        .ok_or_else(|| t!("export.missing_cli").to_string())?;
    let candidate = dir.join(format!("md-work-cli{}", std::env::consts::EXE_SUFFIX));
    if candidate.is_file() {
        Ok(candidate)
    } else {
        Err(t!("export.missing_cli").to_string())
    }
}

enum PastedImage {
    Bytes { bytes: Vec<u8>, kind: ImageKind },
    File(PathBuf),
}

struct StoredImages {
    markdown: String,
    failed_uploads: Vec<String>,
    error: Option<String>,
}
