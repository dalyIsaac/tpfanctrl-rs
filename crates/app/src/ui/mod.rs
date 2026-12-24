//! The main window.

mod chart;
mod editor;
mod theme;

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Sender, SyncSender, sync_channel};
use std::thread;
use std::time::Duration;

use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender};
use futures_util::StreamExt;
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Div, ElementId, FocusHandle, FontWeight,
    KeyDownEvent, MouseDownEvent, MouseMoveEvent, Pixels, QuitMode, ScrollHandle, SharedString,
    Stateful, Task, TitlebarOptions, Window, WindowBounds, WindowOptions, div, prelude::*, px,
    relative, size,
};
use tpfan_core::smart::{self, FULL_SPEED};
use tpfan_core::{Command, Mode, SensorReading, tray};

use crate::controller::{Msg, Update};
use crate::platform;
use chart::History;
use editor::Editor;
use theme::Theme;

const LOG_LINES: usize = 200;

/// Windows waits five seconds before it ends programs at logoff.
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(4);

#[cfg_attr(not(windows), allow(dead_code))]
pub enum UiEvent {
    Update(Update),
    ToggleWindow,
    ShowWindow,
    /// Asked for in the menu of the tray icon. The answer means that the window has got this and
    /// decides what to do.
    Exit(SyncSender<()>),
    /// The controller has handed the fan back and ended.
    Exited,
}

/// How long to wait for a window that might hang.
const EXIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Exits through the window, which warns if there are unsaved changes. If it does not react, the
/// program ends regardless.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn request_exit(to_ui: &UnboundedSender<UiEvent>, to_controller: Sender<Msg>) {
    request_exit_within(EXIT_TIMEOUT, to_ui, to_controller);
}

fn request_exit_within(
    timeout: Duration,
    to_ui: &UnboundedSender<UiEvent>,
    to_controller: Sender<Msg>,
) {
    let (received, wait) = sync_channel(1);
    let _ = to_ui.unbounded_send(UiEvent::Exit(received));
    thread::spawn(move || {
        if wait.recv_timeout(timeout).is_err() {
            let _ = to_controller.send(Msg::Shutdown(None));
        }
    });
}

pub struct Options {
    pub start_hidden: bool,
    pub stay_on_top: bool,
    pub config_path: PathBuf,
}

/// Runs the UI until the program should end.
pub fn run(options: Options, controller: Sender<Msg>, mut events: UnboundedReceiver<UiEvent>) {
    let app = gpui_platform::application().with_quit_mode(QuitMode::Explicit);
    app.run(move |cx: &mut App| {
        // At logoff gpui ends the process right after this, so wait for the fan to be handed back.
        let for_quit = controller.clone();
        cx.on_app_quit(move |_| {
            let (ack, done) = sync_channel(1);
            let _ = for_quit.send(Msg::Shutdown(Some(ack)));
            let _ = done.recv_timeout(SHUTDOWN_TIMEOUT);
            async {}
        })
        .detach();

        // Leave space for the title bar, which gpui adds.
        let available = cx
            .primary_display()
            .map_or(px(700.0), |d| d.visible_bounds().size.height - px(48.0));
        let height = px(700.0).min(available).max(px(400.0));
        let bounds = Bounds::centered(None, size(px(860.0), height), cx);
        let window_options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(720.0), px(560.0).min(height))),
            titlebar: Some(TitlebarOptions {
                title: Some("tpfanctrl".into()),
                ..Default::default()
            }),
            show: !options.start_hidden,
            focus: !options.start_hidden,
            app_id: Some("tpfanctrl".into()),
            ..Default::default()
        };
        let stay_on_top = options.stay_on_top;
        let window = cx.open_window(window_options, move |window, cx| {
            platform::prepare_window(window, stay_on_top);
            cx.new(|cx| MainView::new(controller, options.config_path, window, cx))
        });

        cx.spawn(async move |cx| {
            let window = match window.await {
                Ok(window) => window,
                Err(error) => {
                    platform::message(&format!("Cannot open the window: {error}"));
                    return cx.update(|cx| cx.quit());
                }
            };
            while let Some(event) = events.next().await {
                let handled = match event {
                    UiEvent::Exited => break,
                    event => window.update(cx, |view, window, cx| {
                        let is_visible = platform::is_window_visible(window);
                        match view.handle(event, is_visible, cx) {
                            Some(true) => platform::show_window(window),
                            Some(false) => platform::hide_window(window),
                            None => {}
                        }
                    }),
                };
                if handled.is_err() {
                    break; // the window is gone
                }
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
}

struct MainView {
    /// Of the window as a whole, so that it gets key presses.
    focus: FocusHandle,
    controller: Sender<Msg>,
    config_path: PathBuf,
    current: Option<Update>,
    history: History,
    log: Vec<SharedString>,
    log_scroll: ScrollHandle,
    /// Horizontal mouse position over the history chart, as a fraction.
    hover: Option<f32>,
    plot: Rc<Cell<Bounds<Pixels>>>,
    editor: Option<Editor>,
    /// Shown for a moment instead of the caption of the curve.
    note: Option<(SharedString, Task<()>)>,
    /// The focus returns there after editing.
    edit_button: FocusHandle,
    /// The last click has opened or closed the editor. If it was the first one of a double-click,
    /// the second one must not have an effect on what is there now.
    ignore_repeated_clicks: bool,
}

impl MainView {
    fn new(
        controller: Sender<Msg>,
        config_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_window_appearance(window, |_, _, cx| cx.notify())
            .detach();
        let view = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            if platform::HAS_TRAY {
                let _ = view.update(cx, |view, cx| view.forget_question(cx));
                platform::hide_window(window);
            } else {
                let _ = view.update(cx, |view, cx| view.exit(cx));
            }
            false
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // For example when "Try again" succeeds, which removes the button.
        cx.on_focus_lost(window, |this, window, cx| window.focus(&this.focus, cx))
            .detach();
        Self {
            focus,
            controller,
            config_path,
            current: None,
            history: History::default(),
            log: vec![],
            log_scroll: ScrollHandle::new(),
            hover: None,
            plot: Rc::default(),
            editor: None,
            note: None,
            edit_button: cx.focus_handle().tab_index(0).tab_stop(true),
            ignore_repeated_clicks: false,
        }
    }

    fn update(&mut self, mut update: Update, cx: &mut Context<Self>) {
        if let (Some(temp), 0) = (update.snapshot.max_temp, update.snapshot.read_errors) {
            self.history.push(temp);
        }
        if !update.log.is_empty() {
            self.log
                .extend(update.log.drain(..).map(SharedString::from));
            let excess = self.log.len().saturating_sub(LOG_LINES);
            self.log.drain(..excess);
            self.log_scroll.scroll_to_bottom();
        }
        self.current = Some(update);
        self.follow_config(cx);
        cx.notify();
    }

    /// Returns whether to show or hide the window.
    fn handle(&mut self, event: UiEvent, is_visible: bool, cx: &mut Context<Self>) -> Option<bool> {
        match event {
            UiEvent::Update(update) => {
                self.update(update, cx);
                None
            }
            UiEvent::Exit(received) => {
                let _ = received.try_send(());
                (!self.exit(cx)).then_some(true)
            }
            UiEvent::ShowWindow => {
                self.forget_question(cx);
                Some(true)
            }
            UiEvent::ToggleWindow => {
                self.forget_question(cx);
                Some(!is_visible)
            }
            UiEvent::Exited => None,
        }
    }

    fn send(&self, message: Msg) {
        let _ = self.controller.send(message);
    }

    fn header(&self, theme: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let status = match &self.current {
            Some(u) if u.disconnected => "Not connected".to_string(),
            Some(u) => tray::mode_summary(&u.snapshot, &u.config),
            None => "Starting".to_string(),
        };
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("tpfanctrl"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.muted)
                    .child(status),
            )
            .child(
                button("edit", "Edit configuration", theme)
                    .on_click(cx.listener(|this, _, _, _| platform::open_file(&this.config_path))),
            )
            .child(
                button("reload", "Reload", theme)
                    .on_click(cx.listener(|this, _, _, _| this.send(Msg::ReloadConfig))),
            )
            .child(
                button("exit", "Exit", theme).on_click(cx.listener(|this, event, _, cx| {
                    if !is_repeated(event) {
                        this.exit(cx);
                    }
                })),
            )
    }

    fn fault_banner(
        &self,
        short: bool,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let update = self.current.as_ref()?;
        let fault = update.snapshot.fault.clone()?;
        let retry = update.disconnected.then(|| {
            button("retry", "Try again", theme)
                .on_click(cx.listener(|this, _, _, _| this.send(Msg::Retry)))
        });
        Some(
            div()
                .debug_selector(|| "fault".into())
                .flex_none()
                .flex()
                .items_center()
                .gap_3()
                .p_3()
                .rounded_lg()
                .bg(theme.critical.opacity(0.12))
                .border_1()
                .border_color(theme.critical)
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.critical)
                        .child("!"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(short, |text| text.line_clamp(2))
                        .child(fault),
                )
                .children(retry),
        )
    }

    fn temperature_card(&self, theme: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.current.as_ref();
        let unit = current.map(|u| u.snapshot.unit).unwrap_or_default();
        let max = current.and_then(|u| u.snapshot.max_temp);
        let dot = match (current, max) {
            (Some(u), Some(temp)) => theme.temperature(temp, u.config.icon_levels),
            _ => theme.muted,
        };
        let sensor = current.map_or("", |u| u.snapshot.max_sensor_name());
        let hottest = if sensor.is_empty() {
            "No reading yet".to_string()
        } else {
            format!("Hottest: {sensor}")
        };

        let cycle = current.map_or(5, |u| u.config.cycle_secs) as usize;
        let hovered = self.hover.and_then(|x| self.history.at(x));
        let caption = match hovered {
            Some((0, temp)) => format!("{} now", unit.format(temp)),
            Some((ago, temp)) => format!("{}, {} ago", unit.format(temp), duration(ago * cycle)),
            None => format!("Last {}", duration(chart::HISTORY * cycle)),
        };

        let (low, high) = self.history.range();
        let plot = self.plot.clone();
        let history = chart::history_chart(&self.history, self.hover, theme, move |bounds| {
            plot.set(bounds)
        });

        card(theme)
            .flex_1()
            .min_w_0()
            .flex()
            .gap_5()
            .child(
                div()
                    .w(px(130.0))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .child(
                        div()
                            .text_size(px(52.0))
                            .line_height(px(58.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(max.map_or("–".to_string(), |t| {
                                format!("{}°", unit.from_celsius(t))
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_color(theme.muted)
                            .child(div().size(px(8.0)).rounded_full().bg(dot))
                            .child(hottest),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(caption_text(theme, caption))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .gap_2()
                            .child(
                                axis(theme)
                                    .child(unit.from_celsius(high).to_string())
                                    .child(unit.from_celsius(low).to_string()),
                            )
                            .child(
                                div()
                                    .id("history")
                                    .flex_1()
                                    .min_w_0()
                                    .on_mouse_move(cx.listener(
                                        |this, event: &MouseMoveEvent, _, cx| {
                                            let plot = this.plot.get();
                                            if plot.size.width > px(0.0) {
                                                let x = event.position.x - plot.left();
                                                this.hover = Some(x / plot.size.width);
                                                cx.notify();
                                            }
                                        },
                                    ))
                                    .on_hover(cx.listener(|this, inside: &bool, _, cx| {
                                        if !inside {
                                            this.hover = None;
                                            cx.notify();
                                        }
                                    }))
                                    .child(history),
                            ),
                    ),
            )
    }

    fn fan_card(&self, theme: Theme) -> impl IntoElement {
        let snapshot = self.current.as_ref().map(|u| &u.snapshot);
        let ready = snapshot.is_some_and(|s| s.ready);
        let rpm = snapshot.map_or([0, 0], |s| s.rpm);
        let level = match snapshot {
            Some(s) if s.ready => smart::describe_level(s.fan_ctrl),
            _ => "–".into(),
        };
        let speed = |name: &'static str, rpm: u16| {
            div()
                .flex()
                // Bottom-aligned, with line heights that put both text sizes on one baseline.
                .items_end()
                .line_height(px(18.0))
                .gap_2()
                .child(div().w(px(44.0)).text_color(theme.muted).child(name))
                .child(
                    div()
                        .text_2xl()
                        .line_height(px(24.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(if ready { rpm.to_string() } else { "–".into() }),
                )
                .child(div().text_color(theme.muted).child("RPM"))
        };
        card(theme)
            .w(px(210.0))
            .flex_none()
            .flex()
            .flex_col()
            .justify_between()
            .child(caption_text(theme, "Fan"))
            .child(speed("Fan 1", rpm[0]))
            // A second fan that never turns is a second fan that does not exist.
            .when(rpm[1] > 0, |card| card.child(speed("Fan 2", rpm[1])))
            .child(div().text_color(theme.muted).child(level))
    }

    fn mode_controls(&self, short: bool, theme: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshot = self.current.as_ref().map(|u| &u.snapshot);
        let enabled = snapshot.is_some_and(|s| !s.read_only);
        let mode = snapshot.map(|s| s.mode);
        let profile = snapshot.map_or(0, |s| s.profile);
        let manual_level = snapshot.map_or(0, |s| s.manual_level);
        let profiles = self.current.iter().flat_map(|u| &u.config.profiles);

        let mut modes = vec![(
            "BIOS".into(),
            Command::SetMode(Mode::Bios),
            mode == Some(Mode::Bios),
        )];
        modes.extend(profiles.enumerate().map(|(i, p)| {
            let selected = mode == Some(Mode::Smart) && profile == i;
            (p.name.clone().into(), Command::SetProfile(i), selected)
        }));
        let manual = mode == Some(Mode::Manual);
        modes.push(("Manual".into(), Command::SetManual(manual_level), manual));

        let levels = (0..=7).chain([FULL_SPEED]).map(|level| {
            let label: SharedString = match level {
                0 => "Off".into(),
                FULL_SPEED => "Full".into(),
                level => level.to_string().into(),
            };
            (label, Command::SetManual(level), manual_level == level)
        });
        let hint: SharedString = match &self.current {
            // The curve below is a draft, and can be the one of another profile.
            Some(u)
                if self.editor.is_some()
                    && enabled
                    && mode == Some(Mode::Smart)
                    && !u.snapshot.held =>
            {
                let other = self.edited_profile() != Some(profile);
                let name = u.config.profiles.get(profile).filter(|_| other);
                let of = name.map_or(String::new(), |p| format!(" of {}", p.name));
                format!("The fan follows the saved curve{of}.").into()
            }
            Some(u) => tray::explanation(&u.snapshot).into(),
            None => "".into(),
        };

        div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .child(self.segments("mode", modes, enabled, theme, cx))
            .when(manual, |row| {
                row.child(self.segments("level", levels, enabled, theme, cx))
            })
            .when(!short, |row| {
                let text = hint.clone();
                row.child(
                    div()
                        .debug_selector(move || text.into())
                        .text_color(theme.muted)
                        .child(hint),
                )
            })
    }

    fn segments(
        &self,
        id: &'static str,
        items: impl IntoIterator<Item = (SharedString, Command, bool)>,
        enabled: bool,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let items = items
            .into_iter()
            .enumerate()
            .map(|(i, (label, command, selected))| {
                div()
                    .id((id, i))
                    .debug_selector({
                        let label = label.clone();
                        move || format!("{id}-{label}")
                    })
                    .px_3()
                    .py_1()
                    // Profiles can have long names.
                    .max_w(px(200.0))
                    .truncate()
                    .rounded_md()
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .child(label)
                    .map(|item| match (selected, enabled) {
                        (true, true) => item
                            .bg(theme.accent)
                            .text_color(theme.on_accent)
                            .font_weight(FontWeight::MEDIUM),
                        (false, true) => item.cursor_pointer().hover(|s| s.bg(theme.hover)),
                        (_, false) => item.text_color(theme.muted).opacity(0.6),
                    })
                    .when(enabled, |item| {
                        item.tab_index(0)
                            .focus_visible(|s| s.border_color(theme.text))
                            .on_click(cx.listener(move |this, _, _, _| {
                                this.send(Msg::Command(command.clone()));
                            }))
                    })
            })
            .collect::<Vec<_>>();
        div()
            .flex()
            .gap_1()
            .p_1()
            .rounded_lg()
            .bg(theme.card)
            .border_1()
            .border_color(theme.border)
            .children(items)
    }

    fn sensors_card(&self, theme: Theme) -> impl IntoElement {
        let rows: Vec<AnyElement> = match &self.current {
            Some(update) => update
                .snapshot
                .sensors
                .iter()
                .filter(|s| s.temp.is_some() || update.config.show_all_sensors)
                .map(|s| sensor_row(s, update, theme).into_any_element())
                .collect(),
            None => vec![],
        };
        card(theme)
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(caption_text(theme, "Sensors"))
            .child(
                div()
                    .id("sensors")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(rows),
            )
    }

    fn curve_card(&self, theme: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.current.as_ref();
        let profile = current.and_then(|u| u.config.profiles.get(u.snapshot.profile));
        let unit = current.map(|u| u.snapshot.unit).unwrap_or_default();
        let temp = current.and_then(|u| u.snapshot.max_temp);
        let name = profile.map_or("", |p| &p.name);
        let content = profile.map(|profile| {
            let range = chart::curve_range(&profile.levels);
            let (low, high) = range;
            let top = profile
                .levels
                .iter()
                .map(|l| l.temp)
                .next_back()
                .unwrap_or(high);
            let x = chart::curve_x(range, top);
            div()
                .flex_1()
                .flex()
                .gap_2()
                .child(
                    axis(theme)
                        .pb_5()
                        .child("BIOS")
                        .child("6")
                        .child("3")
                        .child("Off"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().flex_1().child(chart::curve_chart(
                            &profile.levels,
                            range,
                            temp,
                            3,
                            theme,
                            |_, _| {},
                        )))
                        .child(
                            div()
                                .relative()
                                .h(px(20.0))
                                .text_xs()
                                .text_color(theme.muted)
                                .child(div().absolute().left_0().bottom_0().child(unit.format(low)))
                                .child(
                                    div()
                                        .absolute()
                                        .left(relative(x))
                                        .ml(px(-14.0))
                                        .bottom_0()
                                        .child(unit.format(top)),
                                ),
                        ),
                )
        });
        let caption = match temp {
            Some(temp) => format!("Curve: {name} (dashed: now, {})", unit.format(temp)),
            None => format!("Curve: {name}"),
        };
        card(theme)
            .debug_selector(|| "curve".into())
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(match &self.note {
                        Some((note, _)) => {
                            let text = note.clone();
                            caption_text(theme, note.clone())
                                .debug_selector(move || text.into())
                                .text_color(theme.text)
                                .flex_1()
                                .min_w_0()
                        }
                        None => caption_text(theme, caption).flex_1().min_w_0(),
                    })
                    .children(profile.map(|_| {
                        button("edit-curve", "Edit", theme)
                            .debug_selector(|| "Edit curve".into())
                            .track_focus(&self.edit_button)
                            // The caption stays in line with the one of the sensors.
                            .my(px(-8.0))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.edit_curve(window, cx);
                            }))
                    })),
            )
            .children(content)
    }

    fn log_card(&self, theme: Theme) -> Div {
        card(theme)
            .debug_selector(|| "log".into())
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .child(caption_text(theme, "Log"))
            .child(
                div()
                    .id("log")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.log_scroll)
                    .text_xs()
                    .children(self.log.iter().cloned().map(|line| div().child(line))),
            )
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::new(window.appearance());
        let height = window.viewport_size().height;
        // On a small screen there is no space for everything.
        let short = height < px(480.0);
        let small = height < px(640.0);
        let log_fits = height >= px(545.0);
        let editing = self.editor.is_some();
        let compact = short || small && editing;
        // It has a second row of buttons.
        let manual = self
            .current
            .as_ref()
            .is_some_and(|u| u.snapshot.mode == Mode::Manual);
        self.select_focused_step(window);
        div()
            .id("window")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.editor_key(event, window, cx) {
                    return;
                }
                let stroke = &event.keystroke;
                if stroke.key == "tab" && stroke.modifiers.shift {
                    window.focus_prev(cx);
                } else if stroke.key == "tab" {
                    window.focus_next(cx);
                }
            }))
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                if event.click_count == 1 {
                    this.ignore_repeated_clicks = false;
                } else if this.ignore_repeated_clicks {
                    cx.stop_propagation();
                }
            }))
            .size_full()
            // In case that it is still not enough, for example with a long fault.
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(theme.background)
            .text_color(theme.text)
            .text_sm()
            .when(cfg!(windows), |view| view.font_family("Segoe UI"))
            .child(self.header(theme, cx))
            .children(self.fault_banner(short, theme, cx))
            .map(|view| {
                if compact {
                    return view.child(self.live_values(theme));
                }
                view.child(
                    div()
                        .h(px(170.0))
                        .flex_none()
                        .flex()
                        .gap_3()
                        .child(self.temperature_card(theme, cx))
                        .child(self.fan_card(theme)),
                )
            })
            .when(!(short && editing), |view| {
                view.child(self.mode_controls(short, theme, cx))
            })
            .children(self.editor_card(compact, theme, cx))
            .when(!editing, |view| {
                view.child(
                    div()
                        .flex_1()
                        .min_h(px(120.0))
                        .flex()
                        .gap_3()
                        .child(self.sensors_card(theme))
                        .child(self.curve_card(theme, cx)),
                )
                .when(log_fits && !(small && manual), |view| {
                    view.child(self.log_card(theme).h(px(if small { 90.0 } else { 130.0 })))
                })
            })
    }
}

fn card(theme: Theme) -> Div {
    div()
        .p_4()
        .rounded_xl()
        .bg(theme.card)
        .border_1()
        .border_color(theme.border)
}

fn caption_text(theme: Theme, text: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .truncate()
        .text_xs()
        .text_color(theme.muted)
        .child(text.into())
}

/// A column of labels next to a chart, spread from top to bottom.
fn axis(theme: Theme) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_col()
        .justify_between()
        .items_end()
        .text_xs()
        .line_height(px(12.0))
        .text_color(theme.muted)
}

/// The second click of a double-click must not answer the question that the first one has raised.
fn is_repeated(event: &ClickEvent) -> bool {
    event.click_count() > 1
}

fn button(id: impl Into<ElementId>, label: &'static str, theme: Theme) -> Stateful<Div> {
    plain_button(id, label, theme)
        .cursor_pointer()
        .hover(|s| s.bg(theme.hover))
        .tab_index(0)
        .focus_visible(|s| s.border_color(theme.accent))
}

/// Does not show that it can be used.
fn plain_button(id: impl Into<ElementId>, label: &'static str, theme: Theme) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || label.into())
        .flex_none()
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .bg(theme.card)
        .child(label)
}

fn sensor_row(sensor: &SensorReading, update: &Update, theme: Theme) -> impl IntoElement {
    let unit = update.snapshot.unit;
    // 20-100 °C covers everything a laptop does.
    let fraction = sensor
        .temp
        .map_or(0.0, |t| ((t - 20) as f32 / 80.0).clamp(0.02, 1.0));
    let color = match sensor.temp {
        Some(temp) if !sensor.ignored => theme.temperature(temp, update.config.icon_levels),
        _ => theme.muted,
    };
    let value = sensor.temp.map_or("n/a".into(), |t| unit.format(t));
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_3()
        .child(div().w(px(32.0)).flex_none().child(sensor.name.clone()))
        .child(
            div()
                .flex_1()
                .h(px(6.0))
                .rounded_full()
                .bg(theme.track)
                .child(
                    div()
                        .h_full()
                        .w(relative(fraction))
                        .rounded_full()
                        .bg(color),
                ),
        )
        .child(
            div()
                .w(px(56.0))
                .flex_none()
                .text_right()
                .when(sensor.ignored, |d| d.text_color(theme.muted))
                .child(value),
        )
}

fn duration(seconds: usize) -> String {
    match (seconds / 60, seconds % 60) {
        (0, s) => format!("{s} s"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s} s"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        KeyUpEvent, Keystroke, Modifiers, MouseButton, MouseUpEvent, TestAppContext,
        VisualTestContext, WindowHandle,
    };
    use std::sync::mpsc::{Receiver, channel};
    use tpfan_core::sim::SimEc;
    use tpfan_core::{Config, Engine, Snapshot};

    pub(super) fn update_with(config: &str) -> Update {
        let (config, _) = Config::parse(config);
        let mut engine = Engine::new(SimEc::default(), config.clone());
        engine.tick();
        Update {
            snapshot: engine.snapshot().clone(),
            config: Arc::new(config),
            log: engine.take_log(),
            disconnected: false,
        }
    }

    pub(super) fn open(
        cx: &mut TestAppContext,
        update: Update,
    ) -> (WindowHandle<MainView>, Receiver<Msg>, VisualTestContext) {
        let (send, receive) = channel();
        let window =
            cx.add_window(|window, cx| MainView::new(send, PathBuf::from("test.ini"), window, cx));
        window
            .update(cx, |view, _, cx| view.update(update, cx))
            .unwrap();
        let visual = VisualTestContext::from_window(window.into(), cx);
        visual.simulate_resize(size(px(860.0), px(700.0)));
        visual.run_until_parked();
        (window, receive, visual)
    }

    pub(super) fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not shown"));
        cx.simulate_click(bounds.center(), Modifiers::default());
    }

    pub(super) fn double_click(cx: &mut VisualTestContext, selector: &'static str) {
        click(cx, selector);
        click_nth(cx, selector, 2);
    }

    /// One click of several in quick succession.
    pub(super) fn click_nth(cx: &mut VisualTestContext, selector: &'static str, nth: usize) {
        let position = cx.debug_bounds(selector).unwrap().center();
        cx.simulate_event(MouseDownEvent {
            position,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: nth,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            position,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: nth,
        });
    }

    fn command(messages: &Receiver<Msg>) -> Option<Command> {
        match messages.try_recv() {
            Ok(Msg::Command(command)) => Some(command),
            _ => None,
        }
    }

    #[gpui::test]
    fn mode_buttons_send_commands(cx: &mut TestAppContext) {
        let update =
            update_with("Level=50 0\nMenuLabelSM1=Quiet/\nLevel2=40 1\nMenuLabelSM2=Cool/");
        let (_, messages, mut cx) = open(cx, update);
        click(&mut cx, "mode-BIOS");
        assert_eq!(command(&messages), Some(Command::SetMode(Mode::Bios)));
        click(&mut cx, "mode-Quiet");
        assert_eq!(command(&messages), Some(Command::SetProfile(0)));
        click(&mut cx, "mode-Cool");
        assert_eq!(command(&messages), Some(Command::SetProfile(1)));
        click(&mut cx, "mode-Manual");
        assert_eq!(command(&messages), Some(Command::SetManual(7)));
    }

    #[gpui::test]
    fn levels_are_offered_in_manual_mode_only(cx: &mut TestAppContext) {
        let (window, messages, mut visual) = open(cx, update_with("Active=2"));
        assert!(visual.debug_bounds("level-3").is_none());
        window
            .update(cx, |view, _, cx| view.update(update_with("Active=3"), cx))
            .unwrap();
        visual.run_until_parked();
        click(&mut visual, "level-3");
        assert_eq!(command(&messages), Some(Command::SetManual(3)));
        click(&mut visual, "level-Full");
        assert_eq!(command(&messages), Some(Command::SetManual(64)));
    }

    #[gpui::test]
    fn monitoring_only_disables_the_controls(cx: &mut TestAppContext) {
        let (_, messages, mut cx) = open(cx, update_with("Active=0"));
        click(&mut cx, "mode-Manual");
        assert!(messages.try_recv().is_err());
    }

    #[gpui::test]
    fn a_missing_driver_can_be_retried(cx: &mut TestAppContext) {
        let update = Update {
            snapshot: Snapshot {
                fault: Some("no driver".into()),
                read_only: true,
                ..Snapshot::default()
            },
            config: Arc::default(),
            log: vec![],
            disconnected: true,
        };
        let (_, messages, mut cx) = open(cx, update);
        click(&mut cx, "Try again");
        assert!(matches!(messages.try_recv(), Ok(Msg::Retry)));
    }

    #[gpui::test]
    fn header_buttons(cx: &mut TestAppContext) {
        let (_, messages, mut cx) = open(cx, update_with(""));
        assert!(cx.debug_bounds("Try again").is_none());
        click(&mut cx, "Reload");
        assert!(matches!(messages.try_recv(), Ok(Msg::ReloadConfig)));
        click(&mut cx, "Exit");
        assert!(matches!(messages.try_recv(), Ok(Msg::Shutdown(None))));
    }

    pub(super) fn press(cx: &mut VisualTestContext, keys: &'static str) {
        for key in keys.split(' ') {
            cx.simulate_keystrokes(key);
            let keystroke = Keystroke::parse(key).unwrap();
            cx.simulate_event(KeyUpEvent { keystroke });
        }
    }

    #[gpui::test]
    fn works_with_the_keyboard(cx: &mut TestAppContext) {
        let (_, messages, mut cx) = open(cx, update_with(""));
        press(&mut cx, "tab tab enter");
        assert!(matches!(messages.try_recv(), Ok(Msg::ReloadConfig)));
        press(&mut cx, "tab tab enter");
        assert_eq!(command(&messages), Some(Command::SetMode(Mode::Bios)));
        press(&mut cx, "shift-tab enter");
        assert!(matches!(messages.try_recv(), Ok(Msg::Shutdown(None))));
    }

    #[gpui::test]
    fn keyboard_works_after_the_focused_button_has_gone(cx: &mut TestAppContext) {
        let mut update = update_with("");
        update.disconnected = true;
        update.snapshot.fault = Some("no driver".into());
        let (window, messages, mut visual) = open(cx, update);
        press(&mut visual, "tab tab tab tab enter");
        assert!(matches!(messages.try_recv(), Ok(Msg::Retry)));
        window
            .update(cx, |view, _, cx| view.update(update_with(""), cx))
            .unwrap();
        visual.run_until_parked();
        press(&mut visual, "tab tab enter");
        assert!(matches!(messages.try_recv(), Ok(Msg::ReloadConfig)));
    }

    #[gpui::test]
    fn everything_fits_into_a_small_window(cx: &mut TestAppContext) {
        let (_, _messages, mut cx) = open(cx, update_with(""));
        assert!(cx.debug_bounds("log").is_some());
        for height in [560.0, 545.0, 544.0, 520.0, 500.0, 480.0, 479.0, 400.0] {
            let window = size(px(720.0), px(height));
            cx.simulate_resize(window);
            cx.run_until_parked();
            let all = Bounds::new(gpui::Point::default(), window);
            for part in ["Exit", "mode-BIOS", "Edit curve", "curve"] {
                let bounds = cx.debug_bounds(part).unwrap();
                assert!(bounds.is_contained_within(&all), "{part} at {height}");
            }
            let log = cx.debug_bounds("log");
            assert_eq!(log.is_some(), height >= 545.0);
            assert!(log.is_none_or(|b| b.is_contained_within(&all)), "{height}");
            assert!(cx.debug_bounds("curve").unwrap().size.height > px(100.0));
        }
        assert!(cx.debug_bounds("log").is_none(), "nothing covers the curve");
        click(&mut cx, "Edit curve");
        assert!(cx.debug_bounds("editor").is_some());
    }

    #[gpui::test]
    fn a_fault_in_manual_mode_leaves_space_for_the_curve(cx: &mut TestAppContext) {
        let mut update = update_with("Active=3");
        let (window, _messages, mut visual) = open(cx, update.clone());
        update.snapshot.fault = Some("The EC did not accept the fan level. ".repeat(6));
        for fault in [false, true] {
            if fault {
                let update = update.clone();
                window
                    .update(cx, |view, _, cx| view.update(update, cx))
                    .unwrap();
            }
            for (height, editing) in [(560.0, false), (400.0, false), (560.0, true), (400.0, true)]
            {
                visual.simulate_resize(size(px(720.0), px(height)));
                visual.run_until_parked();
                let part = if editing { "editor" } else { "curve" };
                if visual.debug_bounds(part).is_none() {
                    let button = if editing { "Edit curve" } else { "Cancel" };
                    click(&mut visual, button);
                }
                let bounds = visual.debug_bounds(part).unwrap();
                let which = format!("{part} at {height}, fault: {fault}: {bounds:?}");
                assert!(bounds.size.height >= px(120.0), "{which}");
                assert!(visual.debug_bounds("log").is_none(), "{which}");
                // Only the smallest window with a fault has to scroll, and not for the editor.
                if editing || !fault || height > 400.0 {
                    assert!(bounds.bottom() <= px(height), "{which}");
                }
                if editing {
                    let chart = visual.debug_bounds("edit-chart").unwrap();
                    assert!(chart.size.height >= px(80.0), "{which}, {chart:?}");
                }
            }
        }
    }

    #[test]
    fn exit_does_not_depend_on_the_window() {
        let shutdown = |result| matches!(result, Ok(Msg::Shutdown(None)));
        let (to_ui, mut events) = futures_channel::mpsc::unbounded();
        let (to_controller, messages) = channel();
        // Long enough for the slowest machine.
        request_exit_within(Duration::from_secs(600), &to_ui, to_controller.clone());
        let Ok(UiEvent::Exit(received)) = events.try_recv() else {
            panic!("the window is not asked");
        };
        received.send(()).unwrap();
        let message = messages.recv_timeout(Duration::from_millis(200));
        assert!(message.is_err(), "it decides");

        // It hangs.
        request_exit(&to_ui, to_controller.clone());
        assert!(shutdown(messages.recv_timeout(EXIT_TIMEOUT * 30)));
        // It has gone.
        drop(events);
        request_exit(&to_ui, to_controller);
        assert!(shutdown(messages.recv_timeout(EXIT_TIMEOUT * 30)));
    }

    #[gpui::test]
    fn long_profile_names_do_not_push_buttons_out(cx: &mut TestAppContext) {
        let name = "Long name ".repeat(12);
        let config = format!("Active=2\nMenuLabelSM1={name}/\nLevel2=40 1\nMenuLabelSM2={name}/");
        let (_, _messages, mut cx) = open(cx, update_with(&config));
        for width in [720.0, 860.0] {
            cx.simulate_resize(size(px(width), px(700.0)));
            cx.run_until_parked();
            for part in ["Edit configuration", "Exit", "mode-BIOS", "mode-Manual"] {
                let bounds = cx.debug_bounds(part).unwrap();
                assert!(
                    bounds.right() <= px(width) && bounds.left() >= px(0.0),
                    "{part}"
                );
            }
        }
    }

    #[gpui::test]
    fn log_and_history_are_bounded(cx: &mut TestAppContext) {
        let (window, _messages, _) = open(cx, update_with(""));
        window
            .update(cx, |view, _, cx| {
                for i in 0..LOG_LINES + 50 {
                    let mut update = update_with("");
                    update.log = vec![format!("line {i}")];
                    view.update(update, cx);
                }
                assert_eq!(view.log.len(), LOG_LINES);
                assert_eq!(view.log.last().unwrap().as_ref(), "line 249");
                assert_eq!(view.history.len(), chart::HISTORY);
            })
            .unwrap();
    }

    #[test]
    fn durations() {
        assert_eq!(duration(45), "45 s");
        assert_eq!(duration(600), "10 min");
        assert_eq!(duration(75), "1 min 15 s");
    }
}
