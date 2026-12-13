use super::{AppWindow, CandidateRow};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{
    self, Key, Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent,
};
use slint::{ComponentHandle, LogicalPosition, LogicalSize, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

struct TestPlatform {
    window: Rc<MinimalSoftwareWindow>,
    now: Rc<Cell<Duration>>,
}

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.now.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Drag {
    start: i32,
    target: i32,
    selecting: bool,
    additive: bool,
}

struct Fixture {
    ui: AppWindow,
    now: Rc<Cell<Duration>>,
    drags: Rc<RefCell<Vec<Drag>>>,
    finished: Rc<Cell<u32>>,
}

const VISIBLE_ROWS: usize = 40;
// At the compact size below, the table body occupies y=211..445.
const INSIDE: LogicalPosition = LogicalPosition::new(200., 268.);
const ABOVE: LogicalPosition = LogicalPosition::new(200., 190.);
const BELOW: LogicalPosition = LogicalPosition::new(200., 465.);

impl Fixture {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let now = Rc::new(Cell::new(Duration::ZERO));
        platform::set_platform(Box::new(TestPlatform {
            window: window.clone(),
            now: now.clone(),
        }))
        .unwrap();
        let ui = AppWindow::new().unwrap();
        let drags = Rc::new(RefCell::new(Vec::new()));
        let captures = drags.clone();
        ui.on_drag_select_candidates(move |start, target, selecting, additive| {
            captures.borrow_mut().push(Drag {
                start,
                target,
                selecting,
                additive,
            });
        });
        let finished = Rc::new(Cell::new(0));
        let captures = finished.clone();
        ui.on_selection_changed(move || captures.set(captures.get() + 1));

        ui.set_has_export(true);
        ui.set_selected_page(1);
        ui.set_candidate_tags_width(444);
        ui.show().unwrap();
        window.set_size(LogicalSize::new(800., 480.));
        let fixture = Self {
            ui,
            now,
            drags,
            finished,
        };
        fixture.set_rows(1, false);
        fixture
    }

    fn set_rows(&self, rank_offset: i32, selected: bool) {
        // Sparse ranks represent a filtered view. Callbacks use visible indices.
        let rows: Vec<_> = (0..VISIBLE_ROWS)
            .map(|index| CandidateRow {
                rank: rank_offset + 2 * index as i32,
                score: "90".into(),
                selected,
                ..Default::default()
            })
            .collect();
        self.ui
            .set_candidate_rows(ModelRc::new(VecModel::from(rows)));
        platform::update_timers_and_animations();
    }

    fn dispatch(&self, event: WindowEvent) {
        self.ui.window().dispatch_event(event);
        platform::update_timers_and_animations();
    }

    fn press(&self, position: LogicalPosition) {
        self.move_to(position);
        self.dispatch(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
    }

    fn move_to(&self, position: LogicalPosition) {
        self.dispatch(WindowEvent::PointerMoved { position });
    }

    fn release(&self, position: LogicalPosition) {
        self.dispatch(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
    }

    fn wheel(&self, position: LogicalPosition, delta_x: f32, delta_y: f32) {
        self.dispatch(WindowEvent::PointerScrolled {
            position,
            delta_x,
            delta_y,
        });
    }

    fn advance_frames(&self, count: u32) {
        for _ in 0..count {
            self.now.set(self.now.get() + Duration::from_millis(32));
            platform::update_timers_and_animations();
        }
    }

    fn last_drag(&self) -> Drag {
        *self
            .drags
            .borrow()
            .last()
            .expect("gesture reached the selection callback")
    }
}

#[test]
fn drag_scrolls_both_edges_to_the_end_and_stops_on_release() {
    let fixture = Fixture::new();
    fixture.press(INSIDE);
    let anchor = fixture.last_drag().start;
    assert_eq!(anchor, 1);
    fixture.move_to(BELOW);
    let first_target = fixture.last_drag().target;
    fixture.advance_frames(7);
    assert!(fixture.last_drag().target > first_target);
    fixture.advance_frames(80);
    assert_eq!(fixture.last_drag().target, VISIBLE_ROWS as i32 - 1);
    assert_eq!(fixture.last_drag().start, anchor);
    fixture.release(BELOW);
    assert_eq!(fixture.finished.get(), 1);

    fixture.press(INSIDE);
    let anchor = fixture.last_drag().start;
    assert!(anchor > 30);
    fixture.move_to(ABOVE);
    let first_target = fixture.last_drag().target;
    fixture.advance_frames(7);
    assert!(fixture.last_drag().target < first_target);
    fixture.advance_frames(80);
    assert_eq!(fixture.last_drag().target, 0);
    assert_eq!(fixture.last_drag().start, anchor);
    fixture.release(ABOVE);
    let callbacks = fixture.drags.borrow().len();
    fixture.move_to(BELOW);
    fixture.advance_frames(10);
    assert_eq!(fixture.drags.borrow().len(), callbacks);
    assert_eq!(fixture.finished.get(), 2);
}

#[test]
fn wheel_keeps_the_anchor_and_ctrl_action_while_held() {
    let fixture = Fixture::new();
    fixture.set_rows(15, true);
    fixture.dispatch(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    fixture.press(INSIDE);
    assert_eq!(
        fixture.last_drag(),
        Drag {
            start: 1,
            target: 1,
            selecting: false,
            additive: true
        }
    );
    fixture.dispatch(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });

    fixture.wheel(INSIDE, -100., -120.);
    assert_eq!(fixture.ui.get_candidate_horizontal_offset(), -100.);
    assert_eq!(
        fixture.last_drag(),
        Drag {
            start: 1,
            target: 5,
            selecting: false,
            additive: true
        }
    );
    fixture.wheel(INSIDE, 0., 60.);
    assert_eq!(
        fixture.last_drag(),
        Drag {
            start: 1,
            target: 3,
            selecting: false,
            additive: true
        }
    );
    fixture.release(INSIDE);
    assert_eq!(fixture.finished.get(), 1);
}

#[test]
fn release_cancel_and_filter_refresh_end_edge_scrolling() {
    let fixture = Fixture::new();
    fixture.press(INSIDE);
    fixture.move_to(BELOW);
    fixture.advance_frames(4);
    fixture.release(BELOW);
    let callbacks = fixture.drags.borrow().len();
    fixture.advance_frames(10);
    assert_eq!(fixture.drags.borrow().len(), callbacks);
    assert_eq!(fixture.finished.get(), 1);

    fixture.press(INSIDE);
    fixture.move_to(BELOW);
    fixture.advance_frames(4);
    fixture.dispatch(WindowEvent::PointerExited);
    let callbacks = fixture.drags.borrow().len();
    fixture.advance_frames(10);
    assert_eq!(fixture.drags.borrow().len(), callbacks);
    assert_eq!(fixture.finished.get(), 2);

    fixture.press(INSIDE);
    fixture.move_to(BELOW);
    fixture.advance_frames(4);
    fixture.set_rows(2, false);
    let callbacks = fixture.drags.borrow().len();
    fixture.advance_frames(10);
    fixture.release(BELOW);
    assert_eq!(fixture.drags.borrow().len(), callbacks);
    assert_eq!(fixture.finished.get(), 3);

    fixture.dispatch(WindowEvent::WindowActiveChanged(true));
    fixture.press(INSIDE);
    fixture.move_to(BELOW);
    fixture.advance_frames(4);
    fixture.dispatch(WindowEvent::WindowActiveChanged(false));
    let callbacks = fixture.drags.borrow().len();
    fixture.advance_frames(10);
    fixture.release(BELOW);
    assert_eq!(fixture.drags.borrow().len(), callbacks);
    assert_eq!(fixture.finished.get(), 4);
    fixture.dispatch(WindowEvent::WindowActiveChanged(true));

    // The existing keyboard activation of Select All remains available after a drag.
    let calls = Rc::new(Cell::new(0));
    let captures = calls.clone();
    fixture
        .ui
        .on_select_all_visible(move || captures.set(captures.get() + 1));
    fixture.ui.set_candidate_filters_open(true);
    let select_all = LogicalPosition::new(660., 244.);
    fixture.press(select_all);
    fixture.release(select_all);
    assert_eq!(calls.get(), 1);
    fixture.dispatch(WindowEvent::KeyPressed { text: " ".into() });
    assert_eq!(calls.get(), 2);
}

#[test]
fn parse_inputs_survive_failure_and_cancel_until_results_load() {
    use super::ProgressEvent;
    use slint::Model;
    let fixture = Fixture::new();
    let ui = &fixture.ui;
    super::set_imported_demos(ui, &["match.dem".into()]);
    ui.set_export_directory("D:/Exports".into());
    ui.set_parse_step(2);
    ui.set_parse_started(true);
    ui.set_log_text("Finished".into());
    for event in [ProgressEvent::Cancelled, ProgressEvent::Failed("retry".into()),
                  ProgressEvent::Complete { export_root: "D:/Exports/run".into(), candidates: 0 }] {
        ui.set_busy(true);
        super::update_progress(&ui.as_weak(), event);
        assert_eq!(ui.get_imported_demo_count(), 1);
        assert_eq!(ui.get_imported_demos().row_count(), 1);
    }
    assert!(ui.get_busy());
    super::finish_parse_inputs(ui);
    assert!(!ui.get_busy());
    assert_eq!(ui.get_imported_demo_count(), 0);
    assert_eq!(ui.get_imported_demos().row_count(), 0);
    assert_eq!(ui.get_export_directory(), "D:/Exports");
    assert_eq!(ui.get_log_text(), "Finished");
    assert_eq!(ui.get_parse_step(), 2);
    assert!(ui.get_parse_started());
}
