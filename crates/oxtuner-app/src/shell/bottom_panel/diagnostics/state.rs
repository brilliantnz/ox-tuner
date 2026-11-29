//! The diagnostics view's retained state and poll loop.

use std::{rc::Rc, time::Duration};

use gpui_kit::base::VirtualListScrollHandle;
use gpui_kit::component::IndexPath;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::select::SelectState;
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, Pixels, Size, Subscription, Task, Window,
    px, size,
};
use oxtuner_log::{LogBufferSnapshot, LogRecord};

use crate::i18n::t;

use super::filters::{LevelFilter, SUBSYSTEMS, SubsystemFilter, record_matches};
use super::rows::{record_text, row_height};

/// How often the visible view checks the ring for new records.
const REFRESH: Duration = Duration::from_millis(250);

/// The diagnostics category.
#[expect(
    clippy::struct_excessive_bools,
    reason = "active, paused, follow and follow-pending are independent view states"
)]
pub(crate) struct DiagnosticsView {
    pub(super) active: bool,
    pub(super) paused: bool,
    pub(super) follow: bool,
    pub(super) query: Entity<InputState>,
    pub(super) level: Entity<SelectState<Vec<String>>>,
    pub(super) subsystem: Entity<SelectState<Vec<String>>>,
    pub(super) scroll: VirtualListScrollHandle,
    pub(super) records: Vec<LogRecord>,
    #[expect(
        clippy::rc_buffer,
        reason = "the virtual list takes a shared Vec of measured row sizes"
    )]
    pub(super) row_sizes: Rc<Vec<Size<Pixels>>>,
    pub(super) last_width: Pixels,
    last_revision: u64,
    clear_after: Option<u64>,
    paused_snapshot: Option<LogBufferSnapshot>,
    pub(super) follow_pending: bool,
    pub(super) ring_total: usize,
    pub(super) ring_dropped: u64,
    pub(super) file_dropped: u64,
    pub(super) force_refresh: bool,
    tick: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl DiagnosticsView {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let query = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("app.diagnostics.filter_placeholder"))
        });

        let levels = vec![
            t!("app.diagnostics.filter_all").to_string(),
            "ERROR".to_string(),
            "WARN".to_string(),
            "INFO".to_string(),
            "DEBUG".to_string(),
            "TRACE".to_string(),
        ];
        let level = cx.new(|cx| SelectState::new(levels, Some(IndexPath::new(0)), window, cx));

        let subsystems = std::iter::once(t!("app.diagnostics.filter_all").to_string())
            .chain(SUBSYSTEMS.iter().map(|name| (*name).to_string()))
            .collect::<Vec<_>>();
        let subsystem =
            cx.new(|cx| SelectState::new(subsystems, Some(IndexPath::new(0)), window, cx));

        let subscriptions = vec![
            cx.subscribe_in(&query, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.invalidate(cx);
                }
            }),
            cx.observe(&level, |this, _, cx| this.invalidate(cx)),
            cx.observe(&subsystem, |this, _, cx| this.invalidate(cx)),
        ];

        Self {
            active: false,
            paused: false,
            follow: true,
            query,
            level,
            subsystem,
            scroll: VirtualListScrollHandle::new(),
            records: Vec::new(),
            row_sizes: Rc::new(Vec::new()),
            last_width: px(0.),
            last_revision: 0,
            clear_after: None,
            paused_snapshot: None,
            follow_pending: true,
            ring_total: 0,
            ring_dropped: 0,
            file_dropped: 0,
            force_refresh: true,
            tick: None,
            _subscriptions: subscriptions,
        }
    }

    /// Starts or stops the repaint timer as the tab becomes visible.
    pub(crate) fn set_active(&mut self, active: bool, cx: &mut Context<'_, Self>) {
        if self.active == active {
            return;
        }

        self.active = active;
        if active {
            self.force_refresh = true;
            self.start_tick(cx);
            cx.notify();
        } else {
            self.tick = None;
        }
    }

    /// Shows the records around one filter, with every other filter cleared.
    ///
    /// The caller has already made the tab visible. Follow and pause are reset
    /// so the target is at the live end of the list, and the level and
    /// subsystem pickers go back to All so a filter from an earlier search
    /// cannot hide the record the notification points at.
    pub(crate) fn reveal(
        &mut self,
        filter: Option<String>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.paused = false;
        self.paused_snapshot = None;
        self.follow = true;
        self.follow_pending = true;
        self.clear_after = None;
        self.force_refresh = true;
        self.last_revision = 0;

        self.query.update(cx, |query, cx| {
            query.set_value(filter.unwrap_or_default(), window, cx);
        });
        self.level.update(cx, |level, cx| {
            level.set_selected_index(Some(IndexPath::new(0)), window, cx);
        });
        self.subsystem.update(cx, |subsystem, cx| {
            subsystem.set_selected_index(Some(IndexPath::new(0)), window, cx);
        });

        if self.active {
            self.start_tick(cx);
        }

        cx.notify();
    }

    fn start_tick(&mut self, cx: &mut Context<'_, Self>) {
        self.tick = None;
        if !self.active || self.paused {
            return;
        }

        self.tick = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH).await;

                let keep = this
                    .update(cx, |this, cx| {
                        if !this.active || this.paused {
                            return false;
                        }

                        cx.notify();
                        true
                    })
                    .unwrap_or(false);

                if !keep {
                    break;
                }
            }
        }));
    }

    fn invalidate(&mut self, cx: &mut Context<'_, Self>) {
        self.force_refresh = true;
        cx.notify();
    }

    pub(super) fn toggle_paused(&mut self, cx: &mut Context<'_, Self>) {
        self.paused = !self.paused;

        if self.paused {
            self.paused_snapshot = Some(snapshot(cx));
            self.tick = None;
        } else {
            self.paused_snapshot = None;
            self.start_tick(cx);
        }

        self.force_refresh = true;
        cx.notify();
    }

    pub(super) fn clear_view(&mut self, cx: &mut Context<'_, Self>) {
        let latest = crate::platform::logging::handle(cx)
            .map_or(self.last_revision, |handle| handle.store().revision());

        self.clear_after = Some(latest);
        self.force_refresh = true;
        cx.notify();
    }

    pub(super) fn copy(&self, cx: &mut App) {
        let text = self
            .records
            .iter()
            .map(record_text)
            .collect::<Vec<_>>()
            .join("\n");

        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub(super) fn open_file(cx: &App) {
        let Some(path) = crate::platform::logging::handle(cx).and_then(|handle| handle.path())
        else {
            return;
        };

        let url = format!("file://{}", path.display().to_string().replace(' ', "%20"));
        cx.open_url(&url);
    }

    /// A manual scroll away from the tail turns Follow off, so the next
    /// record cannot yank the view back to the bottom.
    pub(super) fn stop_following_if_scrolled_away(&mut self) {
        if !self.follow || self.follow_pending || self.records.is_empty() {
            return;
        }

        let handle = self.scroll.base_handle();
        let offset = handle.offset().y;
        let bottom = -handle.max_offset().y;
        if offset > bottom + px(1.0) {
            self.follow = false;
        }
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if !self.active {
            return;
        }

        let snapshot = if self.paused {
            let snapshot = self.paused_snapshot.clone().unwrap_or_default();
            if !self.force_refresh && snapshot.revision == self.last_revision {
                return;
            }

            self.last_revision = snapshot.revision;
            snapshot
        } else {
            let Some(handle) = crate::platform::logging::handle(cx) else {
                self.records.clear();
                self.row_sizes = Rc::new(Vec::new());
                self.ring_total = 0;
                self.ring_dropped = 0;
                self.file_dropped = 0;
                self.force_refresh = false;
                return;
            };

            let snapshot = handle.store().snapshot();
            if !self.force_refresh && snapshot.revision == self.last_revision {
                return;
            }

            self.last_revision = snapshot.revision;
            self.file_dropped = handle.file_dropped();
            snapshot
        };

        self.rebuild(snapshot, cx);
        self.follow_pending = self.follow;
        self.force_refresh = false;
    }

    fn rebuild(&mut self, snapshot: LogBufferSnapshot, cx: &App) {
        let query = self.query.read(cx).value().to_lowercase();
        let level = LevelFilter::from_index(
            self.level
                .read(cx)
                .selected_index(cx)
                .map_or(0, |index| index.row),
        );
        let subsystem = SubsystemFilter::from_index(
            self.subsystem
                .read(cx)
                .selected_index(cx)
                .map_or(0, |index| index.row),
        );
        let total = snapshot.records.len();
        let dropped = snapshot.dropped;

        self.records = snapshot
            .records
            .into_iter()
            .filter(|record| {
                self.clear_after
                    .is_none_or(|sequence| record.sequence > sequence)
            })
            .filter(|record| level.allows(record.level))
            .filter(|record| subsystem.matches(&record.target))
            .filter(|record| query.is_empty() || record_matches(record, &query))
            .collect();

        let width = if self.last_width > px(0.) {
            self.last_width
        } else {
            px(700.)
        };
        self.row_sizes = Rc::new(
            self.records
                .iter()
                .map(|record| size(px(0.), row_height(record, width)))
                .collect(),
        );
        self.ring_total = total;
        self.ring_dropped = dropped;
    }
}

fn snapshot(cx: &App) -> LogBufferSnapshot {
    crate::platform::logging::handle(cx).map_or_else(LogBufferSnapshot::default, |handle| {
        handle.store().snapshot()
    })
}
