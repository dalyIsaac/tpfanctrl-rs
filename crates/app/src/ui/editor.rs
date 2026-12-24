//! Editing the fan curve in the window. Shown in place of the sensors, the curve and the log.

use futures_channel::oneshot;
use gpui::{Entity, MouseButton, MouseDownEvent, MouseUpEvent, Point};
use tpfan_core::Config;
use tpfan_core::curve::{Draft, MAX_LEVELS, Problem, delta_for_file};
use tpfan_core::smart::Level;
use tpfan_core::units::Unit;

use super::chart::{Range, TOP_STEP};
use super::*;
use crate::controller::SaveCurve;

/// Shown at least, so that there is space to move steps to.
const RANGE: Range = (30, 100);
/// How far from the middle of a step it can still be grabbed.
const GRAB_DISTANCE: f32 = 12.0;
/// How long it is shown that a curve has been saved.
const NOTE_TIME: Duration = Duration::from_secs(8);

pub struct Editor {
    draft: Draft,
    /// Of the profile, which can disappear meanwhile.
    name: String,
    selected: usize,
    /// One per step, so that Tab reaches each. The focused step is the selected one.
    steps: Vec<FocusHandle>,
    /// Only changes between drags: it must not shift under the mouse.
    range: Range,
    drag: Option<Drag>,
    /// The controller has been asked to save. Until it answers, nothing can be changed.
    saving: bool,
    error: Option<String>,
    /// The user has been told that this discards the changes. Any other action resets it.
    asked: Option<Leave>,
    /// The editor as a whole, to know whether a key is for it.
    focus: FocusHandle,
    plot: Rc<Cell<Bounds<Pixels>>>,
    panel_scroll: ScrollHandle,
}

/// The ways to lose changes.
#[derive(Clone, Copy, PartialEq)]
enum Leave {
    Cancel,
    Exit,
}

struct Drag {
    index: usize,
    /// Where the mouse and the chart were last.
    mouse: Point<Pixels>,
    plot: Bounds<Pixels>,
    /// From the middle of the step to the mouse, so that a click does not move it.
    offset: Point<Pixels>,
    before: Level,
}

impl Editor {
    fn new(draft: Draft, name: String, cx: &App) -> Self {
        let count = draft.levels().len().max(MAX_LEVELS);
        Self {
            name,
            selected: 0,
            steps: (0..count).map(|_| step_handle(cx)).collect(),
            range: chart::edit_range(draft.levels(), RANGE),
            drag: None,
            saving: false,
            error: None,
            asked: None,
            focus: cx.focus_handle(),
            plot: Rc::default(),
            panel_scroll: ScrollHandle::new(),
            draft,
        }
    }

    fn level(&self) -> Level {
        self.draft.levels()[self.selected]
    }

    /// Where a step is in the window.
    fn position(&self, level: Level) -> Point<Pixels> {
        let x = chart::curve_x(self.range, level.temp);
        chart::place(self.plot.get(), (x, chart::level_height(level.fan)))
    }

    /// The temperature and fan level at a position in the window. `None` if there is no space for
    /// the chart.
    fn at(&self, position: Point<Pixels>) -> Option<(i32, u8)> {
        let plot = self.plot.get();
        if plot.size.width <= px(0.0) || plot.size.height <= px(0.0) {
            return None;
        }
        let x = (position.x - plot.left()) / plot.size.width;
        let y = (position.y - plot.top()) / plot.size.height;
        Some((chart::temp_at(self.range, x), chart::fan_at(y)))
    }

    fn step_at(&self, position: Point<Pixels>) -> Option<usize> {
        let distance = |&(_, &level): &(usize, &Level)| {
            let offset = position - self.position(level);
            f32::from(offset.x.abs().max(offset.y.abs()))
        };
        let steps = self.draft.levels().iter().enumerate();
        steps
            .filter(|step| distance(step) <= GRAB_DISTANCE)
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
            .map(|(index, _)| index)
    }

    fn changed(&mut self) {
        self.error = None;
        self.asked = None;
        if self.drag.is_none() {
            self.range = chart::edit_range(self.draft.levels(), self.range);
        }
    }

    fn fail(&mut self, error: impl Into<String>) {
        self.error = Some(error.into());
        self.asked = None;
        // It is the last one below the numbers, which can be all there is space for.
        self.panel_scroll.scroll_to_bottom();
    }

    /// Whether to go on although that discards the changes. The first time, it warns instead.
    fn confirm(&mut self, leave: Leave) -> bool {
        if !self.draft.is_changed() || self.asked == Some(leave) {
            return true;
        }
        self.fail(match leave {
            Leave::Cancel => "Not saved yet. Cancel again to discard the changes.",
            Leave::Exit => "Not saved yet. Exit again to discard the changes.",
        });
        self.asked = Some(leave);
        false
    }

    /// Adds a step next to the selected one if possible, or else where there is space.
    fn add_near_selected(&mut self) -> Option<usize> {
        let levels = self.draft.levels().to_vec();
        let gaps = levels.len() - 1;
        let nearest = [Some(self.selected), self.selected.checked_sub(1)];
        for gap in nearest.into_iter().flatten().chain(0..gaps) {
            let &[a, b, ..] = &levels[gap..] else {
                continue;
            };
            if b.temp - a.temp < 2 {
                continue;
            }
            let (low, high) = (chart::fan_step(a.fan), chart::fan_step(b.fan));
            // Full speed is not a step on the way from 7 to BIOS mode.
            let middle = ((low + high) / 2).min(low.max(7));
            let added = self
                .draft
                .add((a.temp + b.temp) / 2, chart::step_fan(middle));
            if added.is_some() {
                return added;
            }
        }
        let (first, last) = (levels[0], levels[gaps]);
        self.draft
            .add(last.temp + 5, last.fan)
            .or_else(|| self.draft.add(first.temp - 5, first.fan))
    }
}

fn step_handle(cx: &App) -> FocusHandle {
    cx.focus_handle().tab_index(0).tab_stop(true)
}

fn move_temp(draft: &mut Draft, index: usize, by: i32) {
    let level = draft.levels()[index];
    draft.set(index, level.temp + by, level.fan);
}

fn move_fan(draft: &mut Draft, index: usize, by: i32) {
    let level = draft.levels()[index];
    let step = i32::from(chart::fan_step(level.fan)) + by;
    let step = step.clamp(0, i32::from(TOP_STEP)) as u8;
    draft.set(index, level.temp, chart::step_fan(step));
}

fn change_hyst_up(draft: &mut Draft, index: usize, by: i32) {
    let level = draft.levels()[index];
    draft.set_hysteresis(index, level.hyst_up + by, level.hyst_down);
}

fn change_hyst_down(draft: &mut Draft, index: usize, by: i32) {
    let level = draft.levels()[index];
    draft.set_hysteresis(index, level.hyst_up, level.hyst_down + by);
}

fn format_difference(unit: Unit, celsius: i32) -> String {
    // As it is or would be in the file.
    format!("{} {}", delta_for_file(unit, celsius), unit.symbol())
}

impl MainView {
    pub(super) fn edit_curve(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let edited = self.current.as_ref().and_then(|u| {
            let profile = u.snapshot.profile;
            let name = u.config.profiles.get(profile)?.name.clone();
            Some((Draft::new(&u.config, profile)?, name))
        });
        if let Some((draft, name)) = edited {
            let editor = Editor::new(draft, name, cx);
            window.focus(&editor.steps[0], cx);
            self.hover = None;
            self.editor = Some(editor);
            self.ignore_repeated_clicks = true;
            cx.notify();
        }
    }

    pub(super) fn edited_profile(&self) -> Option<usize> {
        self.editor.as_ref().map(|e| e.draft.profile())
    }

    fn close_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor = None;
        self.ignore_repeated_clicks = true;
        window.focus(&self.edit_button, cx);
        cx.notify();
    }

    fn cancel_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What is being saved can no longer be cancelled.
        let Some(editor) = self.editor.as_mut().filter(|e| !e.saving) else {
            return;
        };
        if editor.confirm(Leave::Cancel) {
            self.close_editor(window, cx);
        }
        cx.notify();
    }

    /// Whether the configuration no longer has the curve that is being edited.
    fn is_outdated(&self, editor: &Editor) -> bool {
        let profile = editor.draft.profile();
        self.current.as_ref().is_some_and(|u| {
            let now = u.config.profiles.get(profile);
            now.is_none_or(|p| p.levels != editor.draft.original())
        })
    }

    /// The configuration may have changed. Without changes of the user, show the new curve.
    /// Otherwise the draft stays, with a note, as it cannot be known which of the two is right.
    pub(super) fn follow_config(&mut self, cx: &App) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        if editor.draft.is_changed() || editor.drag.is_some() {
            return;
        }
        let profile = editor.draft.profile();
        let config = self.current.as_ref().map(|u| &u.config);
        match config.and_then(|config| Draft::new(config, profile)) {
            Some(draft) if draft == editor.draft => {}
            Some(draft) => {
                let count = draft.levels().len();
                while editor.steps.len() < count {
                    editor.steps.push(step_handle(cx));
                }
                editor.selected = editor.selected.min(count - 1);
                editor.draft = draft;
                editor.changed();
            }
            None => self.editor = None, // the profile is gone
        }
    }

    /// Ends the program, unless there are unsaved changes and this is the first attempt. Returns
    /// whether it ends.
    pub(super) fn exit(&mut self, cx: &mut Context<Self>) -> bool {
        let ends = match &mut self.editor {
            // Saving can still fail. Once it has succeeded, the program ends.
            Some(e) if e.saving => e.asked.replace(Leave::Exit) == Some(Leave::Exit),
            Some(e) => e.confirm(Leave::Exit),
            None => true,
        };
        if ends {
            self.send(Msg::Shutdown(None));
        }
        cx.notify();
        ends
    }

    /// After a while, the user no longer remembers the question.
    pub(super) fn forget_question(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.editor
            && !editor.saving
            && editor.asked.take().is_some()
        {
            editor.error = None;
            cx.notify();
        }
    }

    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Draft, usize)) {
        if let Some(editor) = &mut self.editor
            && !editor.saving
        {
            change(&mut editor.draft, editor.selected);
            editor.changed();
            cx.notify();
        }
    }

    /// Adds a step at the given temperature and fan level, or else near the selected one.
    fn add_step(&mut self, at: Option<(i32, u8)>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut().filter(|e| !e.saving) else {
            return;
        };
        let added = match at {
            Some((temp, fan)) => editor.draft.add(temp, fan),
            None => editor.add_near_selected(),
        };
        editor.changed();
        match added {
            Some(index) => {
                editor.selected = index;
                window.focus(&editor.steps[index], cx);
            }
            None if editor.draft.levels().len() >= MAX_LEVELS => {
                editor.fail(format!("A curve can have at most {MAX_LEVELS} steps."));
            }
            None => editor.fail("There is no temperature left for another step."),
        }
        cx.notify();
    }

    fn remove_step(&mut self, cx: &mut Context<Self>) {
        self.change(cx, |draft, index| {
            draft.remove(index);
        });
        if let Some(editor) = &mut self.editor {
            editor.selected = editor.selected.min(editor.draft.levels().len() - 1);
        }
    }

    fn save_curve(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else {
            return;
        };
        if editor.saving || !editor.draft.can_save() || self.is_outdated(editor) {
            return;
        }
        let (reply, result) = oneshot::channel();
        self.send(Msg::SaveCurve(SaveCurve {
            profile: editor.draft.profile(),
            original: editor.draft.original().to_vec(),
            levels: editor.draft.levels().to_vec(),
            reply,
        }));
        if let Some(editor) = &mut self.editor {
            editor.drag = None;
            editor.error = None;
            editor.asked = None;
            editor.saving = true;
        }
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = result
                .await
                .unwrap_or_else(|_| Err("The program is about to end.".into()));
            let _ = this.update_in(cx, |this, window, cx| this.saved(result, window, cx));
        })
        .detach();
    }

    fn saved(
        &mut self,
        result: Result<Arc<Config>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(config) => {
                let editor = self.editor.as_ref();
                let exit = editor.is_some_and(|e| e.asked == Some(Leave::Exit));
                if let Some(editor) = editor {
                    let profile = config.profiles.get(editor.draft.profile());
                    let name = profile.map_or(&editor.name, |p| &p.name);
                    self.show_note(format!("Saved the curve of {name}."), cx);
                }
                // The next update has it, too, but reading the EC first takes a moment.
                if let Some(update) = &mut self.current {
                    update.config = config;
                }
                self.close_editor(window, cx);
                if exit {
                    self.send(Msg::Shutdown(None));
                }
            }
            Err(error) => {
                if let Some(editor) = &mut self.editor {
                    editor.saving = false;
                    editor.fail(format!("Not saved. {error}"));
                }
                cx.notify();
            }
        }
    }

    /// The curve shown can be another one than the one that was saved.
    fn show_note(&mut self, text: String, cx: &mut Context<Self>) {
        let hide = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTE_TIME).await;
            let _ = this.update(cx, |this, cx| {
                this.note = None;
                cx.notify();
            });
        });
        self.note = Some((text.into(), hide));
    }

    /// Returns whether the key was for the editor.
    pub(super) fn editor_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(editor) = &mut self.editor else {
            return false;
        };
        let key = event.keystroke.key.as_str();
        // Other keys would select another step or move this one away from the mouse.
        if editor.drag.is_some() {
            if key == "escape"
                && let Some(drag) = editor.drag.take()
            {
                let before = drag.before;
                editor.draft.set(drag.index, before.temp, before.fan);
                editor.changed();
                cx.notify();
            }
            return true;
        }
        if event.keystroke.modifiers.modified() {
            return false;
        }
        // Holding it after a drag must not also discard the changes.
        if key == "escape" {
            if !event.is_held {
                self.cancel_editing(window, cx);
            }
            return true;
        }
        // Not on buttons that have nothing to do with the curve.
        if !self.focus.is_focused(window) && !editor.focus.contains_focused(window, cx) {
            return false;
        }
        match key {
            "left" => self.change(cx, |draft, index| move_temp(draft, index, -1)),
            "right" => self.change(cx, |draft, index| move_temp(draft, index, 1)),
            "up" => self.change(cx, |draft, index| move_fan(draft, index, 1)),
            "down" => self.change(cx, |draft, index| move_fan(draft, index, -1)),
            "pageup" => self.select_neighbour(false, window, cx),
            "pagedown" => self.select_neighbour(true, window, cx),
            // Holding the key must not remove everything.
            "delete" if !event.is_held => {
                self.remove_step(cx);
                if let Some(editor) = &self.editor {
                    window.focus(&editor.steps[editor.selected], cx);
                }
            }
            _ => return false,
        }
        true
    }

    /// Unlike Tab, this also works while the focus is on the numbers, which belong to the selected
    /// step.
    fn select_neighbour(&mut self, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        let last = editor.draft.levels().len() - 1;
        let old = editor.selected;
        editor.selected = match next {
            true => (old + 1).min(last),
            false => old.saturating_sub(1),
        };
        if editor.steps[old].is_focused(window) {
            window.focus(&editor.steps[editor.selected], cx);
        }
        cx.notify();
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut().filter(|e| !e.saving) else {
            return;
        };
        if event.button != MouseButton::Left {
            return;
        }
        if let Some(index) = editor.step_at(event.position) {
            editor.selected = index;
            editor.drag = Some(Drag {
                index,
                mouse: event.position,
                plot: editor.plot.get(),
                offset: event.position - editor.position(editor.level()),
                before: editor.level(),
            });
            window.focus(&editor.steps[index], cx);
            // Otherwise the window takes the focus.
            window.prevent_default();
            cx.notify();
        } else if event.click_count == 2
            && editor.plot.get().contains(&event.position)
            && let Some(at) = editor.at(event.position)
        {
            // A single click would add steps by accident.
            self.add_step(Some(at), window, cx);
            window.prevent_default();
        }
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        if editor.drag.is_none() {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            // The button was released where we were not told, for example over another window.
            return self.end_drag(cx);
        }
        let Some(mut drag) = editor.drag.take() else {
            return;
        };
        let plot = editor.plot.get();
        if drag.plot != plot {
            // The chart has moved, for example because of a fault, and not the mouse.
            let level = editor.draft.levels()[drag.index];
            drag.offset = drag.mouse - editor.position(level);
            drag.plot = plot;
        }
        drag.mouse = event.position;
        let at = editor.at(event.position - drag.offset);
        let index = drag.index;
        editor.drag = Some(drag);
        if let Some((temp, fan)) = at {
            editor.draft.set(index, temp, fan);
            editor.changed();
            cx.notify();
        }
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.editor
            && editor.drag.take().is_some()
        {
            editor.changed();
            cx.notify();
        }
    }

    /// Tab moves the focus from step to step.
    pub(super) fn select_focused_step(&mut self, window: &Window) {
        if let Some(editor) = &mut self.editor
            && editor.drag.is_none()
        {
            let steps = &editor.steps[..editor.draft.levels().len()];
            if let Some(focused) = steps.iter().position(|step| step.is_focused(window)) {
                editor.selected = focused;
            }
        }
    }

    pub(super) fn editor_card(
        &self,
        compact: bool,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let editor = self.editor.as_ref()?;
        let current = self.current.as_ref();
        let unit = current.map(|u| u.snapshot.unit).unwrap_or_default();
        let name = current
            .and_then(|u| u.config.profiles.get(editor.draft.profile()))
            .map_or(&editor.name, |p| &p.name);
        let temp = current.and_then(|u| u.snapshot.max_temp);
        let now = match temp {
            Some(temp) if !compact => format!(" (dashed: now, {})", unit.format(temp)),
            _ => String::new(),
        };
        let outdated = self.is_outdated(editor);
        let idle = !editor.saving;
        let can_save = editor.draft.can_save() && !outdated;

        let toolbar = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .child(
                caption_text(theme, format!("Editing the curve of {name}{now}"))
                    .debug_selector({
                        let text = format!("Editing the curve of {name}");
                        move || text
                    })
                    .flex_1()
                    .min_w_0(),
            )
            .child(
                button_if(idle, "add-step", "Add step", theme)
                    .on_click(cx.listener(|this, _, window, cx| this.add_step(None, window, cx))),
            )
            .child(
                button_if(
                    idle && editor.draft.levels().len() > 1,
                    "remove-step",
                    "Remove step",
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.remove_step(cx))),
            )
            .child(div().w(px(8.0)))
            .child(
                button_if(idle, "cancel", "Cancel", theme).on_click(cx.listener(
                    |this, event, window, cx| {
                        if !is_repeated(event) {
                            this.cancel_editing(window, cx);
                        }
                    },
                )),
            )
            .child(
                save_button(can_save, editor.saving, theme)
                    .on_click(cx.listener(|this, _, window, cx| this.save_curve(window, cx))),
            );

        Some(
            card(theme)
                .debug_selector(|| "editor".into())
                .track_focus(&editor.focus)
                .flex_1()
                .min_h(px(170.0))
                .flex()
                .flex_col()
                .gap_4()
                .when(compact, |card| card.p_3().gap_3())
                .child(toolbar)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .gap_5()
                        .child(self.edit_chart(editor, unit, temp, theme, cx.entity()))
                        .child(
                            self.step_panel(editor, unit, outdated, theme, cx)
                                .when(compact, |panel| panel.gap(px(2.0))),
                        ),
                ),
        )
    }

    fn edit_chart(
        &self,
        editor: &Editor,
        unit: Unit,
        temp: Option<i32>,
        theme: Theme,
        view: Entity<Self>,
    ) -> impl IntoElement {
        let levels = editor.draft.levels();
        let range = editor.range;
        let plot = editor.plot.clone();
        // Mouse events are taken from the window, as a drag may leave the chart.
        let on_paint = move |bounds, window: &mut Window| {
            if plot.replace(bounds).size != bounds.size {
                // The labels depend on it.
                window.on_next_frame(|window, _| window.refresh());
            }
            let on_down = view.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase.capture() {
                    on_down.update(cx, |this, cx| this.mouse_down(event, window, cx));
                }
            });
            let on_move = view.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase.capture() {
                    on_move.update(cx, |this, cx| this.mouse_move(event, cx));
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                if phase.capture() && event.button == MouseButton::Left {
                    view.update(cx, |this, cx| this.end_drag(cx));
                }
            });
        };

        let handles = levels.iter().enumerate().map(|(index, level)| {
            let selected = index == editor.selected;
            div()
                .id(("step", index))
                .debug_selector(move || format!("step-{index}"))
                .track_focus(&editor.steps[index])
                .absolute()
                .left(relative(chart::curve_x(range, level.temp)))
                .top(relative(chart::level_height(level.fan)))
                .size(px(20.0))
                .ml(px(-10.0))
                .mt(px(-10.0))
                .p(px(2.0))
                .rounded_full()
                .border_2()
                .border_color(gpui::transparent_black())
                .focus_visible(|s| s.border_color(theme.text))
                .cursor_grab()
                .child(
                    div()
                        .size_full()
                        .rounded_full()
                        .border_2()
                        .border_color(theme.accent)
                        .bg(if selected { theme.accent } else { theme.card }),
                )
        });

        let height = editor.plot.get().size.height;
        let crowded = height > px(0.0) && height < px(110.0);
        let fan_labels = (0..=TOP_STEP)
            .filter(|step| !crowded || step % 3 == 0)
            .map(|step| {
                let label: SharedString = match step {
                    0 => "Off".into(),
                    8 => "Full".into(),
                    TOP_STEP => "BIOS".into(),
                    step => step.to_string().into(),
                };
                div()
                    .absolute()
                    .right_0()
                    .top(relative(chart::level_height(chart::step_fan(step))))
                    .mt(px(-6.0))
                    .whitespace_nowrap()
                    .child(label)
            });
        let temp_labels = chart::temp_labels(range, unit)
            .into_iter()
            .map(|(x, label)| {
                div()
                    .debug_selector(move || format!("label-{label}"))
                    .absolute()
                    .left(relative(x))
                    .w(px(40.0))
                    .ml(px(-20.0))
                    .bottom_0()
                    .text_center()
                    .child(label.to_string())
            });

        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .text_xs()
            .line_height(px(12.0))
            .text_color(theme.muted)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap(px(14.0))
                    .child(
                        div()
                            .w(px(30.0))
                            .flex_none()
                            .relative()
                            .children(fan_labels),
                    )
                    .child(
                        div()
                            .debug_selector(|| "edit-chart".into())
                            .flex_1()
                            .min_w_0()
                            .relative()
                            .child(chart::curve_chart(
                                levels,
                                range,
                                temp,
                                usize::from(TOP_STEP),
                                theme,
                                on_paint,
                            ))
                            .children(handles),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_none()
                    .h(px(22.0))
                    .ml(px(44.0))
                    .children(temp_labels),
            )
    }

    /// The numbers of the selected step, and what is wrong with the curve. The size does not depend
    /// on that, or the chart would shift during a drag.
    fn step_panel(
        &self,
        editor: &Editor,
        unit: Unit,
        outdated: bool,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        type Change = fn(&mut Draft, usize, i32);
        let level = editor.level();
        // The fan never enters the first step from a cooler one, nor the last from a hotter one.
        // What a file says there can still be removed.
        let is_first = editor.selected == 0;
        let is_last = editor.selected + 1 == editor.draft.levels().len();
        let rows: [(&'static str, String, Change, bool, bool); 4] = [
            (
                "Temperature",
                unit.format(level.temp),
                move_temp,
                true,
                true,
            ),
            (
                "Fan",
                smart::describe_level(level.fan),
                move_fan,
                true,
                true,
            ),
            (
                "Later when heating",
                format_difference(unit, level.hyst_up),
                change_hyst_up,
                !is_first || level.hyst_up > 0,
                !is_first,
            ),
            (
                "Later when cooling",
                format_difference(unit, level.hyst_down),
                change_hyst_down,
                !is_last || level.hyst_down > 0,
                !is_last,
            ),
        ];
        let rows = rows.into_iter().map(|(label, value, change, less, more)| {
            let step = |sign: &'static str, by, enabled| {
                let id = SharedString::from(format!("{label} {sign}"));
                let enabled = enabled && !editor.saving;
                button_if(enabled, id.clone(), sign, theme)
                    .debug_selector(move || id.into())
                    .w(px(26.0))
                    .px_0()
                    .py_0()
                    .text_center()
                    .when(enabled, |button| {
                        button.on_click(cx.listener(move |this, _, _, cx| {
                            this.change(cx, |draft, index| change(draft, index, by));
                        }))
                    })
            };
            div()
                .flex_none()
                .flex()
                .items_center()
                .child(div().flex_1().text_color(theme.muted).child(label))
                .child(step("−", -1, less))
                .child(
                    div()
                        .debug_selector({
                            let value = value.clone();
                            move || format!("{label}: {value}")
                        })
                        .flex_none()
                        .w(px(76.0))
                        .text_center()
                        .child(value),
                )
                .child(step("+", 1, more))
        });

        let normal = self
            .current
            .as_ref()
            .is_some_and(|u| u.config.full_speed_is_normal);
        let (heating, cooling) = editor.draft.thresholds(editor.selected, normal);
        let heating = heating.map(|temp| format!("Heating: from {}.", unit.format(temp)));
        let cooling = cooling.map(|temp| format!("Cooling: from {}.", unit.format(temp)));
        let starts: Vec<_> = heating.into_iter().chain(cooling).collect();
        let starts = starts.join(" ");

        let mut messages = vec![];
        if outdated {
            let profile = editor.draft.profile();
            let current = self.current.as_ref();
            let text = if current.is_some_and(|u| u.config.profiles.get(profile).is_none()) {
                "This curve is no longer in the configuration file."
            } else {
                "The curve has been changed in the configuration file. Cancel and edit that one."
            };
            messages.push((theme.critical, text.into()));
        }
        messages.extend(editor.draft.problems().into_iter().map(|p| match p {
            Problem::Error(text) => (theme.critical, text),
            Problem::Warning(text) => (theme.warning, text),
        }));
        messages.extend(editor.error.iter().map(|e| (theme.critical, e.clone())));
        let hint = messages.is_empty().then(|| {
            div().text_color(theme.muted).child(
                "Drag a step, or move it with the arrow keys. Double-click the chart to add one. \
                 Page Up and Page Down select another.",
            )
        });
        let messages = messages.into_iter().map(|(color, text)| {
            div()
                .debug_selector({
                    let text = text.clone();
                    move || text
                })
                .flex_none()
                .flex()
                .gap_2()
                .child(
                    div()
                        .flex_none()
                        .mt(px(4.0))
                        .size(px(8.0))
                        .rounded_full()
                        .bg(color),
                )
                .child(div().flex_1().min_w_0().child(text))
        });

        div()
            .id("step-panel")
            .debug_selector(|| "step-panel".into())
            .w(px(270.0))
            .flex_none()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&editor.panel_scroll)
            .flex()
            .flex_col()
            .gap_1()
            .children(rows)
            .child(
                div()
                    .flex_none()
                    .pt(px(2.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .text_xs()
                    .line_height(px(16.0))
                    .child(
                        div()
                            .debug_selector({
                                let starts = starts.clone();
                                move || starts
                            })
                            // Also without text, so that nothing below moves.
                            .h(px(16.0))
                            .child(starts),
                    )
                    .children(messages)
                    .children(hint),
            )
    }

    /// Temperature and fan in one line, for when there is little space.
    pub(super) fn live_values(&self, theme: Theme) -> impl IntoElement {
        let snapshot = self.current.as_ref().map(|u| &u.snapshot);
        let unit = snapshot.map(|s| s.unit).unwrap_or_default();
        let max = snapshot.and_then(|s| s.max_temp);
        let ready = snapshot.is_some_and(|s| s.ready);
        let rpm = snapshot.map_or([0, 0], |s| s.rpm);
        let value = |name: &str, value: String| {
            div()
                .flex()
                .gap_2()
                .child(div().text_color(theme.muted).child(name.to_string()))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(value))
        };
        let speed = |rpm: u16| {
            if ready {
                format!("{rpm} RPM")
            } else {
                "–".into()
            }
        };
        let level = match snapshot {
            Some(s) if ready => smart::describe_level(s.fan_ctrl),
            _ => "–".into(),
        };
        card(theme)
            .debug_selector(|| "live-values".into())
            .flex_none()
            .py_2()
            .flex()
            .gap_6()
            .child(value(
                "Temperature",
                max.map_or("–".into(), |temp| unit.format(temp)),
            ))
            .child(value("Fan 1", speed(rpm[0])))
            .when(rpm[1] > 0, |row| row.child(value("Fan 2", speed(rpm[1]))))
            .child(value("Set to", level))
    }
}

fn button_if(
    enabled: bool,
    id: impl Into<ElementId>,
    label: &'static str,
    theme: Theme,
) -> Stateful<Div> {
    if enabled {
        button(id, label, theme)
    } else {
        plain_button(id, label, theme)
            .text_color(theme.muted)
            .opacity(0.6)
    }
}

fn save_button(enabled: bool, saving: bool, theme: Theme) -> Stateful<Div> {
    if !enabled {
        return button_if(false, "save", "Save", theme);
    }
    plain_button("save", if saving { "Saving…" } else { "Save" }, theme)
        .bg(theme.accent)
        .border_color(theme.accent)
        .text_color(theme.on_accent)
        // It keeps the focus while saving.
        .tab_index(0)
        .focus_visible(|s| s.border_color(theme.text))
        .map(|button| match saving {
            true => button.opacity(0.6),
            false => button.cursor_pointer().hover(|s| s.opacity(0.85)),
        })
}

#[cfg(test)]
mod tests {
    use super::super::tests::{click, click_nth, double_click, open, press, update_with};
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowHandle, WindowVisibility};
    use std::sync::mpsc::Receiver;
    use tpfan_core::smart::BIOS;

    const TWO_PROFILES: &str = "Active=2\nMenuLabelSM1=Quiet/\nMenuLabelSM2=Cool/\n\
        Level=50 0\nLevel=60 3\nLevel=80 7\nLevel2=40 1\nLevel2=70 7\n";

    struct Fixture {
        window: WindowHandle<MainView>,
        messages: Receiver<Msg>,
        cx: VisualTestContext,
    }

    fn edit(cx: &mut TestAppContext, config: &str) -> Fixture {
        let (window, messages, mut cx) = open(cx, update_with(config));
        click(&mut cx, "Edit curve");
        Fixture {
            window,
            messages,
            cx,
        }
    }

    impl Fixture {
        fn with<R>(&mut self, f: impl FnOnce(&mut MainView) -> R) -> R {
            let result = self
                .window
                .update(&mut self.cx, |view, _, cx| {
                    cx.notify();
                    f(view)
                })
                .unwrap();
            self.cx.run_until_parked();
            result
        }

        fn is_open(&mut self) -> bool {
            let shown = self.shown("editor");
            assert_eq!(self.with(|view| view.editor.is_some()), shown);
            assert_ne!(self.shown("Edit curve"), shown);
            shown
        }

        fn shown(&mut self, selector: &'static str) -> bool {
            self.cx.debug_bounds(selector).is_some()
        }

        /// Temperatures and fan levels.
        fn curve(&mut self) -> Vec<(i32, u8)> {
            self.with(|view| {
                let levels = view.editor.as_ref().unwrap().draft.levels();
                levels.iter().map(|l| (l.temp, l.fan)).collect()
            })
        }

        fn selected(&mut self) -> usize {
            self.with(|view| view.editor.as_ref().unwrap().selected)
        }

        fn error(&mut self) -> Option<String> {
            self.with(|view| view.editor.as_ref().unwrap().error.clone())
        }

        fn curve_hysteresis(&mut self, index: usize) -> (i32, i32) {
            self.with(|view| {
                let level = view.editor.as_ref().unwrap().draft.levels()[index];
                (level.hyst_up, level.hyst_down)
            })
        }

        fn key(&mut self, key: &'static str, is_held: bool) {
            self.cx.simulate_event(KeyDownEvent {
                keystroke: gpui::Keystroke::parse(key).unwrap(),
                is_held,
                prefer_character_input: false,
            });
        }

        fn update(&mut self, config: &str) {
            let update = update_with(config);
            self.window
                .update(&mut self.cx, |view, _, cx| view.update(update, cx))
                .unwrap();
            self.cx.run_until_parked();
        }

        /// Where a temperature and fan level are in the chart.
        fn at(&mut self, temp: i32, fan: u8) -> Point<Pixels> {
            self.with(|view| {
                let editor = view.editor.as_ref().unwrap();
                editor.position(Level::new(temp, fan))
            })
        }

        fn mouse_down(&mut self, at: Point<Pixels>) {
            let button = MouseButton::Left;
            self.cx
                .simulate_mouse_down(at, button, Modifiers::default());
        }

        fn mouse_move(&mut self, at: Point<Pixels>, button: Option<MouseButton>) {
            self.cx
                .simulate_mouse_move(at, button, Modifiers::default());
        }

        fn drag_to(&mut self, at: Point<Pixels>) {
            self.mouse_move(at, Some(MouseButton::Left));
        }

        fn mouse_up(&mut self, at: Point<Pixels>) {
            let button = MouseButton::Left;
            self.cx.simulate_mouse_up(at, button, Modifiers::default());
        }

        fn double_click(&mut self, at: Point<Pixels>) {
            for click_count in [1, 2] {
                self.cx.simulate_event(MouseDownEvent {
                    position: at,
                    click_count,
                    ..MouseDownEvent::default()
                });
                self.mouse_up(at);
            }
        }

        fn save(&mut self) -> SaveCurve {
            click(&mut self.cx, "Save");
            match self.messages.try_recv() {
                Ok(Msg::SaveCurve(request)) => request,
                _ => panic!("not saved"),
            }
        }

        fn answer(&mut self, request: SaveCurve, answer: Result<&str, &str>) {
            let answer = match answer {
                Ok(config) => Ok(Arc::new(Config::parse(config).0)),
                Err(error) => Err(error.to_string()),
            };
            request.reply.send(answer).unwrap();
            self.cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn dragging_moves_a_step(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        let from = f.at(60, 3);
        // Not grabbed in the middle, which must not matter.
        let offset = gpui::point(px(5.0), px(-4.0));
        f.mouse_down(from + offset);
        assert_eq!(f.selected(), 1);
        f.drag_to(from + offset);
        assert_eq!(f.curve(), [(50, 0), (60, 3), (80, 7)]);
        assert!(!f.with(|v| v.editor.as_ref().unwrap().draft.is_changed()));
        let to = f.at(67, 5);
        f.drag_to(to + offset);
        assert_eq!(f.curve(), [(50, 0), (67, 5), (80, 7)]);
        assert!(f.shown("Temperature: 67 °C") && f.shown("Fan: Level 5"));
        f.mouse_up(to + offset);
        let elsewhere = f.at(75, 1);
        f.mouse_move(elsewhere, None);
        assert_eq!(f.curve(), [(50, 0), (67, 5), (80, 7)]);
        assert!(f.messages.try_recv().is_err(), "nothing is saved yet");
    }

    #[gpui::test]
    fn dragging_goes_on_outside_the_chart(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        let (from, plot) = (f.at(80, 7), f.cx.debug_bounds("edit-chart").unwrap());
        f.mouse_down(from);
        f.drag_to(gpui::point(from.x, px(-500.0)));
        assert_eq!(f.curve()[2], (80, BIOS));
        f.drag_to(gpui::point(px(5000.0), from.y));
        assert_eq!(f.curve()[2], (100, 7), "the edge of the chart");
        let outside = gpui::point(plot.right() + px(20.0), px(5000.0));
        f.drag_to(outside);
        assert_eq!(f.curve()[2], (100, 0));
        let range = |view: &mut MainView| view.editor.as_ref().unwrap().range;
        assert_eq!(f.with(range), RANGE, "does not shift during the drag");
        f.mouse_up(outside);
        assert_eq!(f.with(range), (30, 110), "space to go on");
        f.drag_to(from);
        assert_eq!(f.curve()[2], (100, 0));
    }

    #[gpui::test]
    fn a_lost_mouse_up_ends_the_drag(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        let (from, to, later) = (f.at(60, 3), f.at(65, 4), f.at(75, 6));
        f.mouse_down(from);
        f.drag_to(to);
        f.mouse_move(later, None);
        f.drag_to(later);
        assert_eq!(f.curve()[1], (65, 4));
    }

    #[gpui::test]
    fn escape_undoes_a_drag_and_then_closes(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        let (from, to) = (f.at(60, 3), f.at(65, 4));
        f.mouse_down(from);
        f.drag_to(to);
        press(&mut f.cx, "right delete");
        assert_eq!(f.curve(), [(50, 0), (65, 4), (80, 7)]);
        press(&mut f.cx, "escape");
        assert_eq!(f.curve(), [(50, 0), (60, 3), (80, 7)]);
        f.drag_to(to);
        assert_eq!(f.curve(), [(50, 0), (60, 3), (80, 7)]);
        press(&mut f.cx, "escape");
        assert!(!f.is_open());
        assert!(f.messages.try_recv().is_err());
    }

    #[gpui::test]
    fn steps_stay_in_order(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        let (from, to) = (f.at(60, 3), f.at(95, 3));
        f.mouse_down(from);
        f.drag_to(to);
        let curve = f.curve();
        assert!(curve[1].0 > 70 && curve[1].0 <= 80, "{curve:?}");
        assert_eq!(curve[2], (80, 7));
        assert_eq!(f.selected(), 1);
    }

    #[gpui::test]
    fn only_a_double_click_adds_a_step(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        let empty = f.at(70, 5);
        f.cx.simulate_click(empty, Modifiers::default());
        assert_eq!(f.curve().len(), 3);
        f.double_click(empty);
        assert_eq!(f.curve(), [(50, 0), (60, 3), (70, 5), (80, 7)]);
        assert_eq!(f.selected(), 2);
        // On a step, it adds nothing.
        f.double_click(empty);
        assert_eq!(f.curve().len(), 4);
        let plot = f.cx.debug_bounds("edit-chart").unwrap();
        f.double_click(gpui::point(plot.left() + px(40.0), plot.top() - px(15.0)));
        assert_eq!(f.curve().len(), 4, "outside the chart");
    }

    #[gpui::test]
    fn adding_and_removing_with_buttons(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        click(&mut f.cx, "Add step");
        assert_eq!(f.curve(), [(50, 0), (55, 1), (60, 3), (80, 7)]);
        assert_eq!(f.selected(), 1);
        click(&mut f.cx, "Remove step");
        assert_eq!(f.curve(), [(50, 0), (60, 3), (80, 7)]);
        for _ in 0..5 {
            click(&mut f.cx, "Remove step");
        }
        assert_eq!(f.curve().len(), 1, "one is always left");
        for _ in 0..MAX_LEVELS + 5 {
            click(&mut f.cx, "Add step");
        }
        let curve = f.curve();
        assert!(curve.len() > 5 && curve.len() <= MAX_LEVELS, "{curve:?}");
        assert!(f.error().unwrap().contains("at most 16 steps"));
        press(&mut f.cx, "delete");
        assert_eq!(f.curve().len(), curve.len() - 1);
        assert_eq!(f.error(), None);
    }

    #[gpui::test]
    fn works_with_the_keyboard(cx: &mut TestAppContext) {
        let (window, messages, mut visual) = open(cx, update_with(TWO_PROFILES));
        // Header, then BIOS, Quiet, Cool, Manual.
        press(&mut visual, "tab tab tab tab tab tab tab tab enter");
        let mut f = Fixture {
            window,
            messages,
            cx: visual,
        };
        assert!(f.is_open());
        assert_eq!(f.selected(), 0);
        press(&mut f.cx, "tab");
        assert_eq!(f.selected(), 1);
        press(&mut f.cx, "right right left up");
        assert_eq!(f.curve(), [(50, 0), (61, 4), (80, 7)]);
        press(&mut f.cx, "tab up up up");
        assert_eq!(f.curve()[2], (80, BIOS), "full speed, BIOS, and no further");
        press(&mut f.cx, "down down");
        assert_eq!(f.curve()[2], (80, 7));
        press(&mut f.cx, "delete");
        assert_eq!(f.curve(), [(50, 0), (61, 4)]);
        assert_eq!(f.selected(), 1);
        // The minus button of the temperature is next.
        press(&mut f.cx, "tab enter");
        assert_eq!(f.curve(), [(50, 0), (60, 4)]);
        // Back over both steps to Save, Cancel, Remove and Add.
        press(
            &mut f.cx,
            "shift-tab shift-tab shift-tab shift-tab shift-tab shift-tab enter",
        );
        assert_eq!(f.curve().len(), 3);
        press(&mut f.cx, "escape");
        assert!(f.is_open(), "there are changes");
        press(&mut f.cx, "escape");
        assert!(!f.is_open());
        press(&mut f.cx, "enter");
        assert!(f.is_open(), "the focus is back on the button");
    }

    #[gpui::test]
    fn the_numbers_of_each_step_can_be_reached_with_the_keyboard(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "pagedown pagedown pagedown right pageup");
        assert_eq!(f.curve(), [(50, 0), (60, 3), (81, 7)]);
        assert_eq!(f.selected(), 1);
        // Over the last step to the plus button of the temperature, which keeps the focus.
        press(&mut f.cx, "tab tab tab pageup enter");
        assert_eq!(f.curve(), [(50, 0), (61, 3), (81, 7)]);
        press(&mut f.cx, "pageup pageup enter pagedown enter");
        assert_eq!(f.curve(), [(51, 0), (62, 3), (81, 7)]);
    }

    #[gpui::test]
    fn saves_with_the_keyboard(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "up shift-tab enter");
        assert!(matches!(f.messages.try_recv(), Ok(Msg::SaveCurve(_))));
    }

    #[gpui::test]
    fn holding_delete_removes_one_step(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        for is_held in [false, true, true] {
            f.key("delete", is_held);
        }
        assert_eq!(f.curve().len(), 2);
    }

    #[gpui::test]
    fn hysteresis_has_buttons(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "tab");
        click(&mut f.cx, "Later when heating +");
        click(&mut f.cx, "Later when heating +");
        click(&mut f.cx, "Later when cooling +");
        click(&mut f.cx, "Later when heating −");
        assert!(f.shown("Later when heating: 1 °C") && f.shown("Later when cooling: 1 °C"));
        click(&mut f.cx, "Later when cooling −");
        click(&mut f.cx, "Later when cooling −");
        assert!(f.shown("Later when cooling: 0 °C"));
        let request = f.save();
        assert_eq!(
            (request.levels[1].hyst_up, request.levels[1].hyst_down),
            (1, 0)
        );
    }

    #[gpui::test]
    fn saving_asks_the_controller_and_shows_the_new_curve(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "tab");
        click(&mut f.cx, "Save");
        assert!(f.messages.try_recv().is_err(), "nothing has changed");
        press(&mut f.cx, "right");
        let request = f.save();
        assert_eq!(request.profile, 0);
        assert_eq!(request.original[1], Level::new(60, 3));
        assert_eq!(request.levels[1], Level::new(61, 3));
        // Meanwhile nothing changes.
        press(&mut f.cx, "right delete escape");
        assert!(!f.shown("Save"));
        click(&mut f.cx, "Saving…");
        click(&mut f.cx, "Add step");
        click(&mut f.cx, "Cancel");
        assert!(f.is_open() && f.messages.try_recv().is_err());
        assert_eq!(f.curve(), [(50, 0), (61, 3), (80, 7)]);
        let saved = TWO_PROFILES.replace("60 3", "61 3");
        f.answer(request, Ok(&saved));
        assert!(!f.is_open());
        let shown = f.with(|v| v.current.as_ref().unwrap().config.profiles[0].levels[1].temp);
        assert_eq!(shown, 61);
    }

    #[gpui::test]
    fn a_failed_save_keeps_the_editor_open(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "right");
        let request = f.save();
        f.answer(request, Err("The disk is full."));
        assert!(f.is_open());
        assert!(f.shown("Not saved. The disk is full."));
        // Also if there is only little space, with a warning and a banner.
        f.with(|v| v.current.as_mut().unwrap().snapshot.fault = Some("fault ".repeat(30)));
        f.cx.simulate_resize(size(px(720.0), px(400.0)));
        f.cx.run_until_parked();
        press(&mut f.cx, "delete");
        f.with(|v| v.editor.as_mut().unwrap().fail("Short"));
        let panel = f.cx.debug_bounds("step-panel").unwrap();
        let text = f.cx.debug_bounds("Short").unwrap();
        let visible = text.top() >= panel.top() && text.bottom() <= panel.bottom() + px(1.0);
        assert!(visible, "{text:?} in {panel:?}");
        assert_eq!(f.curve(), [(60, 3), (80, 7)]);
        // It can be tried again, and also fails if the controller has ended.
        let request = f.save();
        assert_eq!(f.error(), None);
        drop(request);
        f.cx.run_until_parked();
        assert!(f.error().unwrap().contains("about to end"));
        press(&mut f.cx, "right");
        assert_eq!(f.error(), None);
    }

    #[gpui::test]
    fn cancel_discards_the_changes(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "right");
        click(&mut f.cx, "Cancel");
        assert!(f.shown("Not saved yet. Cancel again to discard the changes."));
        press(&mut f.cx, "right");
        click(&mut f.cx, "Cancel");
        assert!(f.is_open(), "there was another change");
        click(&mut f.cx, "Cancel");
        assert!(!f.is_open());
        assert!(f.messages.try_recv().is_err());
        click(&mut f.cx, "Edit curve");
        assert_eq!(f.curve()[0], (50, 0));
    }

    #[gpui::test]
    fn a_double_click_does_not_answer_the_question(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "right");
        for button in ["Cancel", "Exit"] {
            double_click(&mut f.cx, button);
            assert!(f.is_open() && f.messages.try_recv().is_err(), "{button}");
            assert!(f.error().unwrap().contains("Not saved yet"), "{button}");
        }
        click(&mut f.cx, "Exit");
        assert!(matches!(f.messages.try_recv(), Ok(Msg::Shutdown(None))));

        // The second click of one on "Save" can be on this button.
        click(&mut f.cx, "Cancel");
        click(&mut f.cx, "Cancel");
        click_nth(&mut f.cx, "Edit curve", 2);
        assert!(!f.is_open());
        click(&mut f.cx, "Edit curve");
        assert!(f.is_open());
    }

    #[gpui::test]
    fn questions_are_forgotten_with_the_window(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "right");
        click(&mut f.cx, "Exit");
        let forget = |f: &mut Fixture| {
            let window = f.window;
            window
                .update(&mut f.cx, |view, _, cx| view.forget_question(cx))
                .unwrap();
            f.cx.run_until_parked();
        };
        forget(&mut f);
        assert_eq!(f.error(), None);
        click(&mut f.cx, "Exit");
        assert!(f.messages.try_recv().is_err(), "it asks again");

        // Other errors stay, and so does the wish to exit after saving.
        let request = f.save();
        f.answer(request, Err("The disk is full."));
        forget(&mut f);
        assert!(f.error().unwrap().contains("disk is full"));
        let request = f.save();
        click(&mut f.cx, "Exit");
        forget(&mut f);
        f.answer(request, Ok(TWO_PROFILES));
        assert!(matches!(f.messages.try_recv(), Ok(Msg::Shutdown(None))));
    }

    #[gpui::test]
    fn a_question_does_not_hide_the_warnings(cx: &mut TestAppContext) {
        let mut f = edit(cx, "Active=2\nLevel=50 0\nLevel=60 7\n");
        press(&mut f.cx, "tab delete");
        let problems = f.with(|v| v.editor.as_ref().unwrap().draft.problems());
        let Some(Problem::Warning(warning)) = problems.into_iter().next() else {
            panic!("a fan that is always off is no problem?");
        };
        click(&mut f.cx, "Cancel");
        assert!(f.shown(warning.leak()));
        assert!(f.shown("Not saved yet. Cancel again to discard the changes."));
    }

    #[gpui::test]
    fn updates_do_not_disturb(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        let (from, to, last) = (f.at(60, 3), f.at(65, 4), f.at(66, 5));
        f.mouse_down(from);
        f.update(TWO_PROFILES);
        f.drag_to(to);
        f.update(TWO_PROFILES);
        f.drag_to(last);
        f.mouse_up(last);
        f.update(TWO_PROFILES);
        assert_eq!(f.curve(), [(50, 0), (66, 5), (80, 7)]);
        assert_eq!(f.selected(), 1);
        let update = |view: &mut MainView| {
            let update = view.current.as_mut().unwrap();
            update.snapshot.fault = Some("no driver".into());
            update.disconnected = true;
        };
        f.with(update);
        assert!(f.shown("Try again") && f.is_open());
        assert_eq!(f.curve(), [(50, 0), (66, 5), (80, 7)]);
    }

    #[gpui::test]
    fn hiding_the_window_keeps_the_draft(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        let (from, to, later) = (f.at(60, 3), f.at(65, 4), f.at(75, 6));
        f.mouse_down(from);
        f.drag_to(to);
        f.cx.simulate_visibility_change(WindowVisibility::Hidden);
        f.update(TWO_PROFILES);
        f.cx.simulate_visibility_change(WindowVisibility::Visible);
        // The button was released while the window was hidden.
        f.mouse_move(later, None);
        assert!(f.is_open());
        assert_eq!(f.curve(), [(50, 0), (65, 4), (80, 7)]);
        assert_eq!(f.save().levels[1].temp, 65);
    }

    #[gpui::test]
    fn another_mode_does_not_change_what_is_edited(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "right");
        f.with(|view| view.current.as_mut().unwrap().snapshot.profile = 1);
        f.with(|view| view.current.as_mut().unwrap().snapshot.mode = Mode::Bios);
        assert_eq!(f.curve(), [(51, 0), (60, 3), (80, 7)]);
        let request = f.save();
        assert_eq!((request.profile, request.original[0].temp), (0, 50));
        f.answer(request, Ok(TWO_PROFILES));
        click(&mut f.cx, "Edit curve");
        assert_eq!(f.curve(), [(40, 1), (70, 7)], "the profile shown now");
    }

    #[gpui::test]
    fn follows_a_reload_until_something_is_changed(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "tab tab");
        f.update("Active=2\nLevel=45 0\nLevel=65 7\nLevel2=40 1");
        assert_eq!(f.curve(), [(45, 0), (65, 7)]);
        assert_eq!(f.selected(), 1);
        press(&mut f.cx, "right");
        f.update(TWO_PROFILES);
        assert_eq!(f.curve(), [(45, 0), (66, 7)], "changes are not lost");
        const NOTE: &str =
            "The curve has been changed in the configuration file. Cancel and edit that one.";
        assert!(f.shown(NOTE));
        click(&mut f.cx, "Save");
        assert!(f.messages.try_recv().is_err(), "nor is the other curve");
        f.update("Active=2\nLevel=45 0\nLevel=65 7\nLevel2=40 1");
        assert!(!f.shown(NOTE));
        assert_eq!(f.save().levels[1].temp, 66);
    }

    #[gpui::test]
    fn follows_a_reload_with_more_steps_than_can_be_added(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        let levels: String = (0..30).map(|i| format!("Level={} 3\n", 30 + i)).collect();
        f.update(&levels);
        assert_eq!(f.curve().len(), 30);
        assert!(f.shown("step-29"));
    }

    #[gpui::test]
    fn a_profile_that_disappears(cx: &mut TestAppContext) {
        let one = "Active=2\nLevel=50 0\nLevel=60 3\nLevel=80 7\n";
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "escape");
        f.with(|view| view.current.as_mut().unwrap().snapshot.profile = 1);
        click(&mut f.cx, "Edit curve");
        assert_eq!(f.curve().len(), 2);
        f.update(one);
        assert!(!f.is_open(), "nothing is lost");
        // The keyboard still works.
        press(&mut f.cx, "tab tab enter");
        assert!(matches!(f.messages.try_recv(), Ok(Msg::ReloadConfig)));

        f.update(TWO_PROFILES);
        f.with(|view| view.current.as_mut().unwrap().snapshot.profile = 1);
        click(&mut f.cx, "Edit curve");
        press(&mut f.cx, "right");
        f.update(one);
        assert_eq!(f.curve(), [(41, 1), (70, 7)]);
        click(&mut f.cx, "Save");
        assert!(f.messages.try_recv().is_err());
        assert!(f.shown("Editing the curve of Cool"));
        assert!(f.shown("This curve is no longer in the configuration file."));
    }

    #[gpui::test]
    fn a_chart_that_moves_does_not_change_the_step(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        f.cx.simulate_resize(size(px(720.0), px(560.0)));
        let (from, to) = (f.at(60, 3), f.at(65, 4));
        f.mouse_down(from);
        f.drag_to(to);
        let before = f.cx.debug_bounds("edit-chart").unwrap();
        f.with(|view| {
            let snapshot = &mut view.current.as_mut().unwrap().snapshot;
            snapshot.fault = Some("fault".into());
            snapshot.mode = Mode::Manual;
        });
        assert_ne!(f.cx.debug_bounds("edit-chart").unwrap(), before);
        f.drag_to(to);
        assert_eq!(f.curve()[1], (65, 4));
        f.cx.simulate_resize(size(px(900.0), px(800.0)));
        f.drag_to(to + gpui::point(px(1.0), px(1.0)));
        assert_eq!(f.curve()[1], (65, 4));
        // From there, it still follows the mouse.
        let (now, next) = (f.at(65, 4), f.at(70, 6));
        f.drag_to(to + (next - now));
        assert_eq!(f.curve()[1], (70, 6));
        f.mouse_up(to);
        assert_eq!(f.curve(), [(50, 0), (70, 6), (80, 7)]);
    }

    #[gpui::test]
    fn no_space_for_the_chart_is_no_position(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        let at = f.with(|view| {
            let editor = view.editor.as_mut().unwrap();
            editor.plot.set(Bounds::default());
            editor.at(Point::default())
        });
        assert_eq!(at, None);
    }

    #[gpui::test]
    fn tab_does_not_change_the_step_during_a_drag(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        let (from, to, later) = (f.at(60, 3), f.at(65, 4), f.at(66, 5));
        f.mouse_down(from);
        f.drag_to(to);
        press(&mut f.cx, "tab");
        assert_eq!(f.selected(), 1);
        f.mouse_up(to);
        assert_eq!(f.selected(), 1);
        f.mouse_down(to);
        // Not even if the focus gets lost in another way.
        f.window
            .update(&mut f.cx, |view, window, cx| {
                window.focus(&view.editor.as_ref().unwrap().steps[2], cx)
            })
            .unwrap();
        f.drag_to(later);
        assert_eq!(f.selected(), 1);
        assert_eq!(f.curve(), [(50, 0), (66, 5), (80, 7)]);
        press(&mut f.cx, "escape");
        assert_eq!(f.curve(), [(50, 0), (65, 4), (80, 7)]);
    }

    #[gpui::test]
    fn holding_escape_only_undoes_the_drag(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "right");
        let (from, to) = (f.at(60, 3), f.at(65, 4));
        f.mouse_down(from);
        f.drag_to(to);
        for is_held in [false, true, true, true] {
            f.key("escape", is_held);
        }
        assert_eq!(f.curve(), [(51, 0), (60, 3), (80, 7)]);
        assert_eq!(f.error(), None);
        for is_held in [false, true, true] {
            f.key("escape", is_held);
        }
        assert!(f.is_open() && f.error().unwrap().contains("Cancel again"));
    }

    #[gpui::test]
    fn keys_for_other_buttons_do_not_change_the_curve(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        let before = f.curve();
        // From the first step over Cancel, Remove step and Add step to Manual.
        press(&mut f.cx, "shift-tab shift-tab shift-tab shift-tab");
        press(&mut f.cx, "delete right up pagedown");
        assert_eq!((f.curve(), f.selected()), (before.clone(), 0));
        click(&mut f.cx, "mode-Cool");
        press(&mut f.cx, "delete left down");
        assert_eq!(f.curve(), before);
        // In the editor and on the window they work.
        click(&mut f.cx, "Later when cooling +");
        press(&mut f.cx, "right");
        assert_eq!(f.curve()[0], (51, 0));
        f.window
            .update(&mut f.cx, |view, window, cx| window.focus(&view.focus, cx))
            .unwrap();
        press(&mut f.cx, "delete");
        assert_eq!(f.curve().len(), 2);
    }

    #[gpui::test]
    fn says_when_a_step_starts(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        assert!(
            f.shown("Cooling: from 50 °C."),
            "nothing is below the first"
        );
        click(&mut f.cx, "Later when heating +");
        assert_eq!(f.curve_hysteresis(0), (0, 0));
        press(&mut f.cx, "pagedown");
        click(&mut f.cx, "Later when heating +");
        click(&mut f.cx, "Later when cooling +");
        click(&mut f.cx, "Later when cooling +");
        assert!(f.shown("Heating: from 61 °C. Cooling: from 58 °C."));
        press(&mut f.cx, "pagedown");
        assert!(f.shown("Heating: from 80 °C."));
        click(&mut f.cx, "Later when cooling +");
        assert_eq!(f.curve_hysteresis(2), (0, 0), "nothing is above the last");
        // Two steps at the same level: the fan does not notice.
        press(&mut f.cx, "pageup pageup up up up pagedown");
        assert!(!f.shown("Heating: from 61 °C."));
    }

    #[gpui::test]
    fn useless_hysteresis_from_a_file_can_be_removed(cx: &mut TestAppContext) {
        let mut f = edit(cx, "Active=2\nLevel=50 0 2 0\nLevel=60 7 0 1\n");
        click(&mut f.cx, "Later when heating +");
        click(&mut f.cx, "Later when heating −");
        click(&mut f.cx, "Later when heating −");
        assert_eq!(f.curve_hysteresis(0), (0, 0));
        press(&mut f.cx, "pagedown");
        click(&mut f.cx, "Later when cooling −");
        assert_eq!(f.curve_hysteresis(1), (0, 0));
    }

    #[gpui::test]
    fn hints_name_the_curve_that_is_used(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        assert!(f.shown("The fan follows the saved curve."));
        f.with(|view| view.current.as_mut().unwrap().snapshot.profile = 1);
        assert!(f.shown("The fan follows the saved curve of Cool."));
        f.with(|view| view.current.as_mut().unwrap().snapshot.mode = Mode::Bios);
        assert!(f.shown("The firmware controls the fan."));
        f.with(|view| view.current.as_mut().unwrap().snapshot.mode = Mode::Smart);
        press(&mut f.cx, "right");
        let request = f.save();
        f.answer(request, Ok(TWO_PROFILES));
        // The curve of Cool is shown now, so it must be said that the other one was saved.
        assert!(f.shown("Saved the curve of Quiet."));
        assert!(f.shown("The fan follows the curve below."));
        f.cx.executor().advance_clock(NOTE_TIME);
        f.with(|_| {});
        assert!(!f.shown("Saved the curve of Quiet."));
    }

    #[gpui::test]
    fn labels_are_round_in_fahrenheit(cx: &mut TestAppContext) {
        let mut f = edit(cx, "Active=2\nLevel=122 0\nLevel=140 3\n");
        assert!(f.shown("label-100") && f.shown("label-200"));
        assert!(!f.shown("label-86"));
    }

    #[gpui::test]
    fn exit_warns_again_after_a_failed_save(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "right");
        click(&mut f.cx, "Exit");
        let request = f.save();
        f.answer(request, Err("The disk is full."));
        click(&mut f.cx, "Exit");
        assert!(f.messages.try_recv().is_err());
        assert!(f.error().unwrap().contains("Exit again"));
        click(&mut f.cx, "Temperature +");
        click(&mut f.cx, "Exit");
        assert!(f.messages.try_recv().is_err(), "there was another change");
        click(&mut f.cx, "Cancel");
        assert!(f.is_open(), "and this is another question");
        click(&mut f.cx, "Exit");
        click(&mut f.cx, "Exit");
        assert!(matches!(f.messages.try_recv(), Ok(Msg::Shutdown(None))));
    }

    #[gpui::test]
    fn exit_waits_for_saving(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "right");
        let request = f.save();
        click(&mut f.cx, "Exit");
        assert!(f.messages.try_recv().is_err());
        assert_eq!(f.error(), None, "there is nothing to decide yet");
        f.answer(request, Err("The disk is full."));
        assert!(
            f.messages.try_recv().is_err() && f.is_open(),
            "it was not saved"
        );
        click(&mut f.cx, "Exit");
        assert!(f.messages.try_recv().is_err(), "that is news to the user");
        let request = f.save();
        click(&mut f.cx, "Exit");
        f.answer(request, Ok(TWO_PROFILES));
        assert!(matches!(f.messages.try_recv(), Ok(Msg::Shutdown(None))));
        // It does not wait for ever.
        click(&mut f.cx, "Edit curve");
        press(&mut f.cx, "right");
        let _request = f.save();
        click(&mut f.cx, "Exit");
        click(&mut f.cx, "Exit");
        assert!(matches!(f.messages.try_recv(), Ok(Msg::Shutdown(None))));
    }

    #[gpui::test]
    fn saving_after_the_warning_does_not_exit(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "right");
        click(&mut f.cx, "Exit");
        let request = f.save();
        f.answer(request, Ok(TWO_PROFILES));
        assert!(f.messages.try_recv().is_err() && !f.is_open());
    }

    /// On Windows, this only hides the window.
    #[cfg(not(windows))]
    #[gpui::test]
    fn closing_the_window_asks_like_exit(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "right");
        assert!(!f.cx.simulate_close());
        f.cx.run_until_parked();
        assert!(f.messages.try_recv().is_err());
        assert!(f.error().unwrap().contains("Exit again"));
        f.cx.simulate_close();
        assert!(matches!(f.messages.try_recv(), Ok(Msg::Shutdown(None))));
    }

    #[gpui::test]
    fn exit_asks_before_changes_are_lost(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "right");
        click(&mut f.cx, "Exit");
        assert!(f.messages.try_recv().is_err());
        assert!(f.error().unwrap().contains("Exit again"));
        click(&mut f.cx, "Exit");
        assert!(matches!(f.messages.try_recv(), Ok(Msg::Shutdown(None))));
    }

    #[gpui::test]
    fn warns_of_a_curve_without_cooling(cx: &mut TestAppContext) {
        let mut f = edit(cx, "Active=2\nLevel=50 0\nLevel=60 7\n");
        let before = f.cx.debug_bounds("edit-chart");
        press(&mut f.cx, "tab delete");
        let problems = f.with(|v| v.editor.as_ref().unwrap().draft.problems());
        let Some(Problem::Warning(text)) = problems.into_iter().next() else {
            panic!("a fan that is always off is no problem?");
        };
        assert!(f.shown(text.leak()));
        assert_eq!(f.cx.debug_bounds("edit-chart"), before, "nothing shifts");
        assert_eq!(f.save().levels.len(), 1, "it is allowed");
    }

    #[gpui::test]
    fn fits_into_a_small_window(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        assert!(!f.shown("live-values"));
        for height in [560.0, 400.0] {
            let window = size(px(720.0), px(height));
            f.cx.simulate_resize(window);
            f.cx.run_until_parked();
            assert!(f.shown("live-values"));
            let all = Bounds::new(Point::default(), window);
            for part in [
                "live-values",
                "editor",
                "Save",
                "edit-chart",
                "step-panel",
                "Later when cooling +",
            ] {
                let bounds = f.cx.debug_bounds(part).unwrap();
                assert!(
                    bounds.is_contained_within(&all),
                    "{part} at {height}: {bounds:?}"
                );
            }
            let chart = f.cx.debug_bounds("edit-chart").unwrap().size;
            assert!(
                chart.width > px(300.0) && chart.height > px(80.0),
                "{chart:?}"
            );
            assert_eq!(f.curve().len(), 3);
            let (from, to) = (f.at(60, 3), f.at(62, 4));
            f.mouse_down(from);
            f.drag_to(to);
            assert_eq!(f.curve()[1], (62, 4));
            f.drag_to(from);
            f.mouse_up(from);
            assert_eq!(f.curve()[1], (60, 3));
        }
    }

    #[gpui::test]
    fn uses_the_unit_of_the_file(cx: &mut TestAppContext) {
        let mut f = edit(cx, "Active=2\nLevel=122 0\nLevel=140 3\n");
        assert!(f.shown("Temperature: 122 °F"));
        assert!(f.shown("Later when heating: 0 °F"));
        press(&mut f.cx, "right");
        assert_eq!(f.curve()[0].0, 51);
        assert_eq!(format_difference(Unit::Fahrenheit, 5), "9 °F");

        // Conversions round, which must not show.
        let mut f = edit(cx, "Active=2\nLevel=122 3 4 6\nLevel=140 5\n");
        assert!(f.shown("Later when heating: 4 °F"));
        assert!(f.shown("Later when cooling: 6 °F"));
    }

    #[gpui::test]
    fn the_second_click_does_not_hit_what_appears(cx: &mut TestAppContext) {
        for (height, manual) in [(472.0, true), (592.0, false), (700.0, false)] {
            let config =
                TWO_PROFILES.replace("Active=2", if manual { "Active=3" } else { "Active=2" });
            let (window, messages, visual) = open(cx, update_with(&config));
            let mut f = Fixture {
                window,
                messages,
                cx: visual,
            };
            // Every place that a button can be at, and every one that can appear there.
            for x in (0..86).map(|x| px(x as f32 * 10.0)) {
                f.cx.simulate_resize(size(px(860.0), px(height)));
                f.cx.run_until_parked();
                for button in ["Edit curve", "Cancel"] {
                    let bounds = f.cx.debug_bounds(button).unwrap();
                    let at = Point::new(x, bounds.center().y);
                    if !bounds.contains(&at) {
                        click(&mut f.cx, button);
                        continue;
                    }
                    f.double_click(at);
                    let changed =
                        f.with(|view| view.editor.as_ref().is_some_and(|e| e.draft.is_changed()));
                    assert!(!changed, "{button} at {x:?}, {height}");
                    assert_eq!(f.is_open(), button == "Edit curve");
                }
                assert!(f.messages.try_recv().is_err(), "{x:?}, {height}");
            }
        }
    }

    #[gpui::test]
    fn events_from_the_tray(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "right");
        let handle = |f: &mut Fixture, event, is_visible| {
            let window = f.window;
            window
                .update(&mut f.cx, |view, _, cx| view.handle(event, is_visible, cx))
                .unwrap()
        };
        let exit = |f: &mut Fixture| {
            let (received, answer) = sync_channel(1);
            let shown = handle(f, UiEvent::Exit(received), false);
            answer.try_recv().expect("the program would end regardless");
            shown
        };
        assert_eq!(exit(&mut f), Some(true), "to show the question");
        for (event, is_visible) in [
            (UiEvent::ToggleWindow, true),
            (UiEvent::ToggleWindow, false),
            (UiEvent::ShowWindow, true),
            (UiEvent::ShowWindow, false),
        ] {
            let is_toggle = matches!(event, UiEvent::ToggleWindow);
            let shown = handle(&mut f, event, is_visible);
            assert_eq!(shown, Some(!(is_toggle && is_visible)));
            assert_eq!(exit(&mut f), Some(true), "the question is forgotten");
        }
        assert!(f.messages.try_recv().is_err());
        assert_eq!(
            handle(&mut f, UiEvent::Update(update_with(TWO_PROFILES)), true),
            None
        );
        assert_eq!(exit(&mut f), None);
        assert!(matches!(f.messages.try_recv(), Ok(Msg::Shutdown(None))));
    }

    #[gpui::test]
    fn saves_the_second_profile(cx: &mut TestAppContext) {
        let mut update = update_with(TWO_PROFILES);
        update.snapshot.profile = 1;
        let (window, messages, visual) = open(cx, update);
        let mut f = Fixture {
            window,
            messages,
            cx: visual,
        };
        click(&mut f.cx, "Edit curve");
        press(&mut f.cx, "right");
        let request = f.save();
        assert_eq!(request.profile, 1);
        assert_eq!(request.levels[0], Level::new(41, 1));
    }

    #[gpui::test]
    fn the_mouse_changes_nothing_while_saving(cx: &mut TestAppContext) {
        let mut f = edit(cx, TWO_PROFILES);
        press(&mut f.cx, "right");
        let (from, to) = (f.at(60, 3), f.at(65, 4));
        let _request = f.save();
        let before = f.curve();
        f.mouse_down(from);
        f.drag_to(to);
        f.mouse_up(to);
        f.double_click(to);
        assert_eq!(f.curve(), before);
    }
}
