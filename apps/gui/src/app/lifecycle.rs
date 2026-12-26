use super::util::*;
use super::*;
use crate::official_docs::OfficialDocKind;

impl AppShell {
    /// Remembers the normal rectangle and maximized state after the frame settles.
    ///
    /// Resize and move notifications arrive continuously; the write waits until
    /// they pause so a drag does not rewrite `runtime.toml` on every pixel.
    /// Closing the window flushes whatever is already in memory.
    pub(super) fn remember_window_placement(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !window.is_visible() {
            return;
        }
        let Some(placement) = super::window_place::capture(window) else {
            return;
        };
        if self.config.window == Some(placement) {
            return;
        }
        self.config.window = Some(placement);
        self.window_save_generation = self.window_save_generation.wrapping_add(1);
        let generation = self.window_save_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.window_save_generation == generation {
                    this.save_config(cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn save_config(&self, _cx: &mut Context<Self>) {
        let config = self.config.clone();
        disk::enqueue(move || {
            if let Err(err) = config.save() {
                tracing::warn!(error = %err, "保存设置失败");
            }
        });
    }

    pub(super) fn save_registry(&self, _cx: &mut Context<Self>) {
        let registry = self.workspace_registry.clone();
        disk::enqueue(move || {
            if let Err(err) = registry.save() {
                tracing::warn!(error = %err, "保存工作区列表失败");
            }
        });
    }

    /// Probes workspace folders off the UI thread so the switcher can render
    /// its "missing" markers without touching the filesystem.
    pub(super) fn queue_workspace_presence(&mut self, cx: &mut Context<Self>) {
        let roots: Vec<PathBuf> = self
            .workspace_registry
            .sorted()
            .iter()
            .map(|entry| entry.root())
            .collect();
        cx.spawn(async move |this, cx| {
            let missing = cx
                .background_executor()
                .spawn(async move {
                    roots
                        .into_iter()
                        .filter(|root| !root.is_dir())
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.missing_workspaces = missing.into_iter().collect();
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn start_initialization(
        &mut self,
        root: PathBuf,
        root_exists: bool,
        cx: &mut Context<Self>,
    ) {
        let handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let task_root = root.clone();
            let initial = cx
                .background_executor()
                .spawn(async move {
                    let mut failures = Vec::new();
                    let workspace = match Workspace::open(&task_root) {
                        Ok(workspace) => {
                            if !root_exists && let Err(err) = seed_workspace(&workspace) {
                                failures
                                    .push((NoticeKind::Error, format!("初始化工作区失败：{err}")));
                            }
                            Some(workspace)
                        }
                        Err(err) => {
                            failures.push((
                                NoticeKind::Error,
                                format!("无法打开工作区 {}：{err}", task_root.display()),
                            ));
                            None
                        }
                    };
                    let mut entries = Vec::new();
                    let mut issues = Vec::new();
                    if let Some(workspace) = &workspace {
                        match workspace.refresh() {
                            Ok(scan) => {
                                issues = scan
                                    .issues
                                    .iter()
                                    .map(|issue| {
                                        tracing::warn!(
                                            path = %issue.path.display(),
                                            kind = ?issue.kind,
                                            message = %issue.message,
                                            "扫描工作区发现问题"
                                        );
                                        format!("{}：{}", issue.path.display(), issue.message)
                                    })
                                    .collect();
                                entries = scan
                                    .notebooks
                                    .into_iter()
                                    .map(|notebook| {
                                        load_notebook_entry(notebook, HashSet::new(), false)
                                    })
                                    .collect();
                            }
                            Err(err) => {
                                failures.push((NoticeKind::Error, format!("扫描工作区失败：{err}")))
                            }
                        }
                    }
                    let snapshots =
                        mdwork_core::recovery::list(&mdwork_core::paths::recovery_dir());
                    Initialized {
                        root: task_root,
                        workspace,
                        failures,
                        entries,
                        issues,
                        snapshots,
                    }
                })
                .await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.finish_initialization(initial, window, cx)
                });
            });
        })
        .detach();
    }

    pub(super) fn finish_initialization(
        &mut self,
        initial: Initialized,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.initializing = false;
        for (kind, text) in initial.failures {
            self.notices.push(NoticeItem {
                kind,
                text,
                read: false,
                created: Instant::now(),
            });
        }
        if let Some(workspace) = initial.workspace {
            self.workspace = Some(workspace);
            self.workspace_registry.touch(&initial.root);
            self.save_registry(cx);
        }
        self.notebooks = initial.entries;
        self.scan_issues = initial.issues;
        if self.active_notebook.is_none() {
            self.active_notebook = self.notebooks.first().map(|entry| entry.notebook.marker.id);
        }
        self.ensure_active_root_expanded();
        self.rebuild_sidebar_rows();
        if !initial.snapshots.is_empty() {
            self.recovery = Some(RecoveryDialog {
                entries: initial.snapshots,
            });
            self.focus_panel(panel::RECOVERY, window, cx);
        }
        if self.startup_first_run {
            self.pending_welcome = self.notebooks.first().and_then(|entry| {
                let id = entry.notebook.marker.id;
                entry
                    .tree
                    .iter()
                    .find(|item| item.kind == EntryKind::Note)
                    .map(|item| (id, item.rel_path.to_string()))
            });
        }
        self.start_watcher();
        self.queue_workspace_presence(cx);
        self.restore_session(window, cx);
        cx.notify();
    }

    /// Opens CLI paths and the first-run welcome note once the session has
    /// been restored.
    pub(super) fn finish_startup_opens(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.pending_startup_path.take() {
            self.open_path(&path, window, cx);
        }
        let mut deferred = std::mem::take(&mut self.deferred_paths);
        deferred.extend(std::mem::take(&mut self.pending_extra_paths));
        for path in deferred {
            self.open_path(&path, window, cx);
        }
        if self.docs.is_empty()
            && let Some((id, rel_path)) = self.pending_welcome.take()
        {
            self.open_note_by_id(id, &rel_path, window, cx);
        }
        self.pending_welcome = None;
        self.startup_first_run = false;
        if self.pending_changelog {
            // 只在版本升级后的第一次启动自动打开。标签被用户关闭时
            // `remove_doc_by_id` 会写入 `shown_changelog_version`。
            self.pending_changelog = false;
            self.open_official_doc(OfficialDocKind::Changelog, window, cx);
        }
        if self.pending_welcome_doc {
            // 安装完成后的首次启动打开随包的《欢迎使用墨笺.md》；它是和
            // changelog、mcp 一样的官方只读文档，不在工作区生成示例笔记。
            // 打开时立即记下版本，保证每个安装版本只展示这一次。
            self.pending_welcome_doc = false;
            self.config.shown_welcome_version = mdwork_core::version().to_string();
            self.save_config(cx);
            self.open_official_doc(OfficialDocKind::Welcome, window, cx);
        }
        self.reveal_active(cx);
    }

    pub(super) fn start_watcher(&mut self) {
        self._watcher = None;
        self.changed = None;
        let Some(workspace) = &self.workspace else {
            return;
        };
        match mdwork_core::watch::WorkspaceWatcher::start(workspace.root()) {
            Ok((watcher, rx)) => {
                self._watcher = Some(watcher);
                self.changed = Some(Arc::new(Mutex::new(rx)));
            }
            Err(err) => tracing::warn!(error = %err, "文件监视不可用"),
        }
    }

    pub(super) fn spawn_poller(&self, cx: &mut Context<Self>) {
        let pending = self.pending.clone();
        cx.spawn(async move |this, cx| {
            let mut tick: u32 = 0;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                tick = tick.wrapping_add(1);
                let _ = this.update(cx, |this, cx| {
                    // 预览模式下编辑器没有挂载，读取它的选区没有意义；
                    // 选区抖动还会让整棵预览元素树以 4Hz 反复重绘。
                    let sig = if this.is_preview_mode(cx) {
                        None
                    } else {
                        this.active_doc_entity().map(|doc| {
                            let range = doc.read(cx).editor.read(cx).selected_range();
                            (range.start, range.end)
                        })
                    };
                    if sig != this.selection_sig {
                        this.selection_sig = sig;
                        cx.notify();
                    }
                });
                if tick.is_multiple_of(8) {
                    let _ = this.update(cx, |this, cx| {
                        let live = this.mcp.running();
                        if live != this.mcp_live {
                            this.mcp_live = live;
                            cx.notify();
                        }
                    });
                }
                let paths: Vec<String> = {
                    let mut guard = pending.lock().unwrap_or_else(|err| err.into_inner());
                    std::mem::take(&mut *guard)
                };
                let (disk, theme_paths): (Vec<PathBuf>, Vec<PathBuf>) = this
                    .read_with(cx, |this, _| {
                        let mut disk = Vec::new();
                        if let Some(rx) = &this.changed {
                            let rx = rx.lock().unwrap_or_else(|err| err.into_inner());
                            while let Ok(batch) = rx.try_recv() {
                                disk.extend(batch);
                            }
                        }
                        let mut theme = Vec::new();
                        if let Some(rx) = &this.theme_changed {
                            let rx = rx.lock().unwrap_or_else(|err| err.into_inner());
                            while let Ok(batch) = rx.try_recv() {
                                theme.extend(batch);
                            }
                        }
                        (disk, theme)
                    })
                    .unwrap_or_default();
                if paths.is_empty() && disk.is_empty() && theme_paths.is_empty() {
                    continue;
                }
                let Ok(handle) = this.read_with(cx, |this, _| this.window_handle) else {
                    continue;
                };
                let weak = this.clone();
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if this.initializing {
                            this.deferred_paths.extend(paths);
                        } else {
                            for path in &paths {
                                this.open_path(path, window, cx);
                            }
                        }
                        if !disk.is_empty() {
                            this.handle_external_changes(disk, window, cx);
                        }
                        if !theme_paths.is_empty() {
                            this.handle_theme_paths(theme_paths, window, cx);
                        }
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }

    pub(super) fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        self.reload_generation += 1;
        let generation = self.reload_generation;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { workspace.refresh() })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.reload_generation != generation {
                    return;
                }
                match result {
                    Ok(scan) => {
                        let issues = scan
                            .issues
                            .iter()
                            .map(|issue| {
                                tracing::warn!(
                                    path = %issue.path.display(),
                                    kind = ?issue.kind,
                                    message = %issue.message,
                                    "扫描工作区发现问题"
                                );
                                format!("{}：{}", issue.path.display(), issue.message)
                            })
                            .collect::<Vec<_>>();
                        // 展开状态在应用时读取：后台扫描期间用户可能刚点过箭头，
                        // 用启动时的快照会把刚展开的节点又显示成收起。
                        let current: HashMap<Uuid, (HashSet<String>, bool)> = this
                            .notebooks
                            .iter()
                            .map(|entry| {
                                (
                                    entry.notebook.marker.id,
                                    (entry.expanded.clone(), entry.root_expanded),
                                )
                            })
                            .collect();
                        let entries = scan
                            .notebooks
                            .into_iter()
                            .map(|notebook| {
                                let (expanded, root_expanded) = current
                                    .get(&notebook.marker.id)
                                    .cloned()
                                    .unwrap_or_default();
                                load_notebook_entry(notebook, expanded, root_expanded)
                            })
                            .collect::<Vec<_>>();
                        let active_kept = this.active_notebook.is_some_and(|id| {
                            entries.iter().any(|entry| entry.notebook.marker.id == id)
                        });
                        this.scan_issues = issues;
                        this.notebooks = entries;
                        if !active_kept {
                            this.active_notebook =
                                this.notebooks.first().map(|entry| entry.notebook.marker.id);
                            this.ensure_active_root_expanded();
                        }
                        this.rebuild_sidebar_rows();
                    }
                    Err(err) => this.notify_error(format!("扫描工作区失败：{err}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn reload_entries(&mut self, cx: &mut Context<Self>) {
        if self.renaming.is_some() || self.create_hold > 0 {
            self.defer_entries_reload();
            return;
        }
        self.entries_reload_deferred = false;
        self.entries_generation += 1;
        let generation = self.entries_generation;
        let notebooks: Vec<Notebook> = self
            .notebooks
            .iter()
            .map(|entry| entry.notebook.clone())
            .collect();
        cx.spawn(async move |this, cx| {
            let refreshed = cx
                .background_executor()
                .spawn(async move {
                    notebooks
                        .into_iter()
                        .map(|notebook| {
                            let order = notebook.load_tree_order();
                            let tree = notebook.list_tree().unwrap_or_default();
                            (notebook.marker.id, tree, order)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.entries_generation != generation {
                    return;
                }
                for (id, tree, order) in refreshed {
                    if let Some(entry) = this
                        .notebooks
                        .iter_mut()
                        .find(|entry| entry.notebook.marker.id == id)
                    {
                        entry.tree = tree;
                        entry.order = order;
                        // 展开状态取应用时的最新值：后台扫描期间用户点开的
                        // 文件夹不能被旧快照生成的 rows 立刻盖回去。
                        let expanded = entry.expanded.clone();
                        entry.rows = build_rows(&entry.tree, &expanded, &entry.order);
                    }
                }
                this.rebuild_sidebar_rows();
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn handle_external_changes(
        &mut self,
        paths: Vec<PathBuf>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .filter(|path| !is_atomic_temp(path))
            .collect();
        if paths.is_empty() {
            return;
        }
        let open_paths: Vec<PathBuf> = self
            .docs
            .iter()
            .map(|doc| doc.read(cx).path.clone())
            .collect();
        let needs_scan = paths
            .iter()
            .any(|path| !open_paths.iter().any(|open| paths_equal(open, path)));

        let mut jobs: Vec<(EntityId, PathBuf, String)> = Vec::new();
        for doc in &self.docs {
            let (path, base_hash, official) = {
                let doc = doc.read(cx);
                (
                    doc.path.clone(),
                    doc.base_hash.clone(),
                    doc.official.is_some(),
                )
            };
            // 官方说明文档只显示内置权威正文，不参与磁盘变更重载。
            if !official && paths.iter().any(|changed| paths_equal(changed, &path)) {
                jobs.push((doc.entity_id(), path, base_hash));
            }
        }
        if !jobs.is_empty() {
            let handle = self.window_handle;
            cx.spawn(async move |this, cx| {
                let reads = cx
                    .background_executor()
                    .spawn(async move {
                        jobs.into_iter()
                            .map(|(id, path, base_hash)| {
                                let outcome = match std::fs::read(&path) {
                                    Ok(bytes) => {
                                        let hash = mdwork_core::doc::sha256_hex(&bytes);
                                        if hash == base_hash {
                                            DiskRead::Skip
                                        } else {
                                            DiskRead::Changed(
                                                mdwork_core::doc::decode(&bytes),
                                                hash,
                                            )
                                        }
                                    }
                                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                                        DiskRead::Missing
                                    }
                                    Err(_) => DiskRead::Skip,
                                };
                                (id, outcome)
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        for (id, outcome) in reads {
                            let Some(doc) =
                                this.docs.iter().find(|doc| doc.entity_id() == id).cloned()
                            else {
                                continue;
                            };
                            match outcome {
                                DiskRead::Missing => {
                                    doc.update(cx, |doc, cx| {
                                        doc.mark_conflict(DiskConflict::Removed, cx)
                                    });
                                }
                                DiskRead::Skip => {}
                                DiskRead::Changed(decoded, hash) => {
                                    let (base_hash, dirty) = {
                                        let doc = doc.read(cx);
                                        (doc.base_hash.clone(), doc.dirty)
                                    };
                                    if hash == base_hash {
                                        continue;
                                    }
                                    doc.update(cx, |doc, cx| {
                                        if dirty {
                                            doc.mark_conflict(DiskConflict::Modified, cx);
                                        } else {
                                            doc.apply_disk(decoded, hash, window, cx);
                                        }
                                    });
                                }
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        } else {
            // The read result above is applied in a task; nothing to do here.
        }

        if needs_scan {
            let root = self
                .workspace
                .as_ref()
                .map(|workspace| workspace.root().to_path_buf());
            let notebook_touched = root.is_some_and(|root| {
                paths.iter().any(|path| {
                    path.parent() == Some(root.as_path())
                        || path
                            .file_name()
                            .is_some_and(|name| name == "notebook.toml" || name == "notebook.json")
                })
            });
            if notebook_touched {
                self.reload(cx);
            } else {
                self.reload_entries(cx);
            }
        }
        // 磁盘读取、树刷新与打开文件的各自任务完成后都会单独
        // `cx.notify()`；这里不再无条件重绘整个窗口，避免文件
        // 监视的无关事件让大文档预览反复重建元素树。
    }

    pub(super) fn reload_doc(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.docs.get(index).cloned() else {
            return;
        };
        let path = doc.read(cx).path.clone();
        let error_path = path.clone();
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_executor()
                .spawn(async move {
                    std::fs::read(&path).ok().map(|bytes| {
                        let hash = mdwork_core::doc::sha256_hex(&bytes);
                        (mdwork_core::doc::decode(&bytes), hash)
                    })
                })
                .await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    match read {
                        Some((decoded, hash)) => {
                            doc.update(cx, |doc, cx| doc.apply_disk(decoded, hash, window, cx));
                        }
                        None => {
                            this.notify_error(format!("无法读取 {}", error_path.display()), cx);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(super) fn keep_doc(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(doc) = self.docs.get(index) {
            doc.update(cx, |doc, cx| doc.keep_mine(cx));
        }
        cx.notify();
    }

    pub(super) fn recreate_doc(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(doc) = self.docs.get(index) {
            doc.update(cx, |doc, cx| doc.save_now(cx));
        }
        cx.notify();
    }

    pub(super) fn restore_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Cursors must come from the session on disk: opening tabs rewrites it.
        let saved_cursors = self.session.clone();
        let session = self.session.clone();
        let mut requests = Vec::new();
        for saved in &session.notebooks {
            let Some(notebook) = self
                .notebooks
                .iter()
                .find(|entry| entry.notebook.marker.id == saved.id)
                .map(|entry| entry.notebook.clone())
            else {
                continue;
            };
            for rel_path in &saved.open_notes {
                requests.push(OpenRequest::Notebook {
                    notebook: notebook.clone(),
                    rel_path: rel_path.clone(),
                });
            }
        }
        for path in &session.external_notes {
            let path = PathBuf::from(path);
            // 旧版本会话可能把官方说明文档当普通外部文档记下来；
            // 恢复时跳过，避免它绕过只读校验并以可编辑状态复活。
            if crate::official_docs::kind_for_path(&path).is_some() {
                continue;
            }
            requests.push(OpenRequest::External { path });
        }
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    requests
                        .into_iter()
                        .filter_map(|request| {
                            let result = request.read();
                            result
                                .ok()
                                .map(|(path, decoded, hash)| (request, path, decoded, hash))
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.apply_restored_session(session, saved_cursors, loaded, window, cx);
                });
            });
        })
        .detach();
    }

    pub(super) fn apply_restored_session(
        &mut self,
        session: Session,
        saved_cursors: Session,
        loaded: Vec<(OpenRequest, PathBuf, mdwork_core::doc::DecodedDoc, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (request, path, decoded, hash) in loaded {
            self.insert_doc(request, path, decoded, hash, window, cx);
        }
        if let Some(id) = session.active_notebook
            && self
                .notebooks
                .iter()
                .any(|entry| entry.notebook.marker.id == id)
        {
            self.active_notebook = Some(id);
        }
        self.ensure_active_root_expanded();
        self.rebuild_sidebar_rows();
        if let Some(id) = self.active_notebook
            && let Some(saved) = session.notebook(&id)
            && let Some(active) = &saved.active_note
        {
            self.activate_note(&id, active, cx);
        }
        if let Some(path) = &session.active_external {
            let path = PathBuf::from(path);
            if let Some(index) = self.docs.iter().position(|doc| {
                let doc = doc.read(cx);
                doc.notebook_id.is_none() && doc.path == path
            }) {
                self.active_doc = Some(index);
            }
        } else if let Some(id) = session.active_notebook {
            // Opening external notes above makes the last one active; put the
            // focus back on the notebook note that was active at shutdown.
            if let Some(saved) = session.notebook(&id)
                && let Some(active) = &saved.active_note
            {
                self.activate_note(&id, active, cx);
            }
        }
        self.restore_cursor(&saved_cursors, window, cx);
        self.persist_session(cx);
        self.finish_startup_opens(window, cx);
        cx.notify();
    }

    pub(super) fn restore_cursor(
        &mut self,
        saved: &Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.active_doc else {
            return;
        };
        let Some(doc) = self.docs.get(index).cloned() else {
            return;
        };
        let cursor = {
            let doc = doc.read(cx);
            match doc.notebook_id {
                Some(id) => saved
                    .notebook(&id)
                    .and_then(|entry| entry.cursors.get(&doc.rel_path).copied()),
                None => saved
                    .external_cursors
                    .get(&doc.path.display().to_string())
                    .copied(),
            }
        };
        if let Some(pos) = cursor {
            doc.update(cx, |doc, cx| {
                doc.set_cursor(pos.line, pos.column, window, cx);
            });
        }
    }

    /// 在同一笔记本内重命名/移动笔记（或文件夹）后，同步会话里保存的
    /// 预览/只读状态键，让未打开的笔记也保留原状态。
    pub(super) fn rekey_session_note_paths(
        &mut self,
        notebook_id: Uuid,
        from: &str,
        to: &str,
    ) {
        let prefix = format!("{from}/");
        for notebook in &mut self.session.notebooks {
            if notebook.id != notebook_id {
                continue;
            }
            for list in [&mut notebook.preview_notes, &mut notebook.readonly_notes] {
                for item in list.iter_mut() {
                    if item == from {
                        *item = to.to_string();
                    } else if let Some(rest) = item.strip_prefix(&prefix) {
                        *item = format!("{to}/{rest}");
                    }
                }
            }
        }
    }

    /// 跨笔记本移动后，把源笔记本的预览/只读状态迁移到目标笔记本。
    pub(super) fn move_session_note_paths(
        &mut self,
        source_id: Uuid,
        from: &str,
        dest_id: Uuid,
        to: &str,
    ) {
        let prefix = format!("{from}/");
        let take = |list: &mut Vec<String>| -> Vec<String> {
            let mut moved = Vec::new();
            list.retain(|item| {
                let rekeyed = if item == from {
                    Some(to.to_string())
                } else {
                    item.strip_prefix(&prefix)
                        .map(|rest| format!("{to}/{rest}"))
                };
                if let Some(rekeyed) = rekeyed {
                    moved.push(rekeyed);
                    false
                } else {
                    true
                }
            });
            moved
        };
        let (preview_moved, readonly_moved) = {
            let Some(source) = self
                .session
                .notebooks
                .iter_mut()
                .find(|entry| entry.id == source_id)
            else {
                return;
            };
            (
                take(&mut source.preview_notes),
                take(&mut source.readonly_notes),
            )
        };
        let dest = self.session.notebook_mut(&dest_id);
        for path in preview_moved {
            dest.preview_notes.retain(|item| item != &path);
            dest.preview_notes.push(path);
        }
        for path in readonly_moved {
            dest.readonly_notes.retain(|item| item != &path);
            dest.readonly_notes.push(path);
        }
    }

    /// 当前打开的文档在会话里应记录的预览/只读状态。
    pub(super) fn saved_note_state(&self, request: &OpenRequest) -> (bool, bool) {
        match request {
            OpenRequest::Notebook { notebook, rel_path } => {
                let id = notebook.marker.id;
                self.session
                    .notebooks
                    .iter()
                    .find(|entry| entry.id == id)
                    .map(|entry| {
                        (
                            entry.preview_notes.iter().any(|path| path == rel_path),
                            entry.readonly_notes.iter().any(|path| path == rel_path),
                        )
                    })
                    .unwrap_or((false, false))
            }
            OpenRequest::External { path } => {
                let path = path.display().to_string();
                (
                    self.session
                        .external_preview_notes
                        .iter()
                        .any(|item| item == &path),
                    self.session
                        .external_readonly_notes
                        .iter()
                        .any(|item| item == &path),
                )
            }
            OpenRequest::Official { .. } => (true, false),
        }
    }

    pub(super) fn persist_session(&mut self, cx: &App) {
        fn set_flag(list: &mut Vec<String>, key: &str, enabled: bool) {
            let present = list.iter().any(|item| item == key);
            if enabled && !present {
                list.push(key.to_string());
            } else if !enabled && present {
                list.retain(|item| item != key);
            }
        }

        let prior = self.session.clone();
        let mut session = Session {
            active_notebook: self.active_notebook,
            recent_notes: prior.recent_notes.clone(),
            ..Default::default()
        };

        for entry in &self.notebooks {
            let id = entry.notebook.marker.id;
            let notebook = &entry.notebook;
            let prior_entry = prior.notebook(&id);
            let mut saved = NotebookSession {
                id,
                // 已关闭但仍在磁盘上的笔记沿用之前记录的预览/只读状态；
                // 已删除的条目在这里自然剔除。
                preview_notes: prior_entry
                    .map(|entry| entry.preview_notes.clone())
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|rel| notebook.note_path(rel).is_ok_and(|path| path.is_file()))
                    .collect(),
                readonly_notes: prior_entry
                    .map(|entry| entry.readonly_notes.clone())
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|rel| notebook.note_path(rel).is_ok_and(|path| path.is_file()))
                    .collect(),
                ..Default::default()
            };
            for doc in &self.docs {
                let doc = doc.read(cx);
                if doc.notebook_id == Some(id) && doc.official.is_none() {
                    saved.open_notes.push(doc.rel_path.clone());
                    set_flag(&mut saved.preview_notes, &doc.rel_path, doc.preview_mode);
                    set_flag(&mut saved.readonly_notes, &doc.rel_path, doc.readonly);
                    let (line, column) = doc.cursor(cx);
                    saved
                        .cursors
                        .insert(doc.rel_path.clone(), CursorPos { line, column });
                }
            }
            if let Some(index) = self.active_doc
                && let Some(doc) = self.docs.get(index)
            {
                let doc = doc.read(cx);
                if doc.notebook_id == Some(id) && doc.official.is_none() {
                    saved.active_note = Some(doc.rel_path.clone());
                }
            }
            session.notebooks.push(saved);
        }

        let valid_external = |path: &String| {
            let path_buf = PathBuf::from(path);
            path_buf.is_file() && crate::official_docs::kind_for_path(&path_buf).is_none()
        };
        session.external_preview_notes = prior
            .external_preview_notes
            .into_iter()
            .filter(valid_external)
            .collect();
        session.external_readonly_notes = prior
            .external_readonly_notes
            .into_iter()
            .filter(valid_external)
            .collect();

        for doc in &self.docs {
            let doc = doc.read(cx);
            // 官方发布文档不进会话：退出时若还开着，下次启动由版本标记
            // 决定是否自动打开，而不是被当作普通外部文档恢复成编辑态。
            if doc.notebook_id.is_none() && doc.official.is_none() {
                let path = doc.path.display().to_string();
                set_flag(&mut session.external_preview_notes, &path, doc.preview_mode);
                set_flag(&mut session.external_readonly_notes, &path, doc.readonly);
                let (line, column) = doc.cursor(cx);
                session
                    .external_cursors
                    .insert(path.clone(), CursorPos { line, column });
                session.external_notes.push(path);
            }
        }
        if let Some(index) = self.active_doc
            && let Some(doc) = self.docs.get(index)
        {
            let doc = doc.read(cx);
            if doc.notebook_id.is_none() && doc.official.is_none() {
                session.active_external = Some(doc.path.display().to_string());
            }
        }

        let path = self.session_file();
        let session_for_disk = session.clone();
        disk::enqueue(move || {
            if let Err(err) = session_for_disk.save_to(&path) {
                tracing::warn!(error = %err, "保存会话失败");
            }
        });
        self.session = session;
    }

    pub(super) fn session_file(&self) -> PathBuf {
        match &self.workspace {
            Some(workspace) => mdwork_core::paths::workspace_session_path(workspace.root()),
            None => mdwork_core::paths::session_path(),
        }
    }
}
