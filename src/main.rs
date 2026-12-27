#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // no console window

#[cfg(target_os = "linux")]
mod cosmic;

use chrono::{DateTime, Local, NaiveTime, Timelike};
use eframe::egui::ecolor::{Hsva, HsvaGamma};
use eframe::egui::{self, Align2, Color32, Context, FontId, Id};
use std::sync::{
    atomic::{AtomicBool, Ordering::Relaxed},
    mpsc, Arc,
};
use std::{
    thread,
    time::{Duration, SystemTime},
};

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Settings {
    bg: [u8; 3],
    fg: [u8; 3],
    no_pause: bool,
    sound: bool,
    h12: Option<bool>,
    seconds: bool,
    opacity: u8,
    auto_shrink: bool,
    on_top: bool,
    shrunk_size: Option<egui::Vec2>, // None if the last countdown or clock was not shrunk
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            bg: [0; 3],
            fg: [255; 3],
            no_pause: false,
            sound: true,
            h12: Some(true),
            seconds: true,
            opacity: 100,
            auto_shrink: true,
            on_top: false,
            shrunk_size: None,
        }
    }
}

/// Smallest window that fits the start and settings screens.
const FULL_MIN: egui::Vec2 = egui::vec2(400.0, 450.0);

/// Seconds without mouse movement before a full-screen window hides its controls.
const IDLE: f64 = 2.0;

/// Size of the AM/PM after the clock and the space before it, relative to the digits.
const SUFFIX_SCALE: f32 = 0.35;
const SUFFIX_GAP: f32 = 0.08;

const REPO: &str = "https://github.com/badger-py/timergo";
const LATEST: &str = "https://github.com/badger-py/timergo/releases/latest";

const VERSION: &str = env!("CARGO_PKG_VERSION");

struct Timer {
    end: SystemTime,
    paused: Option<Duration>,
    alarm: Arc<()>, // dropping or replacing this cancels the alarm thread
    until: bool,
    seen_done: bool,
}

#[derive(Default)]
struct App {
    settings: Settings,
    sound: Arc<AtomicBool>,
    timer: Option<Timer>,
    show_clock: bool, // the current time, instead of a timer
    show_settings: bool,
    until_tab: bool,
    h12: bool,
    compact: Option<bool>,
    small_size: Option<egui::Vec2>, // applied once the countdown or clock is shown
    pm: Option<bool>,               // None follows the current time
    minutes: String,
    clock: String,
    error: &'static str,
    pointer: Option<egui::Pos2>,
    pointer_used: f64,                  // when the pointer last moved or clicked
    on_top: bool,                       // what the system was last asked for
    pinner: Option<mpsc::Sender<bool>>, // COSMIC only
    update: Arc<AtomicBool>,            // a newer version is out, until the popup is closed
}

fn parse_version(text: &str) -> Option<Vec<u32>> {
    let numbers = text.trim_start_matches('v').split('.');
    numbers.map(|n| n.parse().ok()).collect()
}

/// Asks GitHub once, in the background. Any failure, like being offline, is ignored.
fn check_update(ctx: Context) -> Arc<AtomicBool> {
    let found = Arc::new(AtomicBool::new(false));
    let result = found.clone();
    thread::spawn(move || {
        // the page redirects to the latest tag, so its address is all that is needed
        let agent = ureq::Agent::config_builder()
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .new_agent();
        let Ok(response) = agent.head(LATEST).call() else {
            return;
        };
        let latest = response
            .headers()
            .get("location")
            .and_then(|url| url.to_str().ok()?.rsplit('/').next())
            .and_then(parse_version);
        if latest.is_some_and(|v| Some(v) > parse_version(VERSION)) {
            result.store(true, Relaxed);
            ctx.request_repaint();
        }
    });
    found
}

/// Alarm runs off the UI thread, so it fires even if the window is not being redrawn.
fn arm(ctx: Context, end: SystemTime, sound: Arc<AtomicBool>) -> Arc<()> {
    let token = Arc::new(());
    let alive = Arc::downgrade(&token);
    thread::spawn(move || {
        while SystemTime::now() < end {
            if alive.upgrade().is_none() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        if alive.upgrade().is_none() {
            return;
        }
        ctx.request_repaint();
        if sound.load(Relaxed) {
            thread::spawn(beep);
        }
        let _ = notify_rust::Notification::new()
            .summary("timergo")
            .body("Time is up")
            .icon("timergo")
            .show();
    });
    token
}

fn countdown_text(left: Duration, with_seconds: bool) -> String {
    let secs = left.as_millis().div_ceil(1000);
    let total = if with_seconds {
        secs
    } else {
        secs.div_ceil(60) * 60
    };
    let (h, m, sec) = (total / 3600, total / 60 % 60, total % 60);
    match (h > 0, with_seconds) {
        (true, true) => format!("{h:02}:{m:02}:{sec:02}"),
        (true, false) => format!("{h:02}:{m:02}"),
        (false, true) => format!("{m:02}:{sec:02}"),
        (false, false) => format!("{m:02}"),
    }
}

/// The current time and, on a 12-hour clock, its AM or PM.
fn clock_text(h12: bool, with_seconds: bool) -> (String, &'static str) {
    let now = Local::now();
    let format = match (h12, with_seconds) {
        (true, true) => "%-I:%M:%S",
        (true, false) => "%-I:%M",
        (false, true) => "%H:%M:%S",
        (false, false) => "%H:%M",
    };
    let suffix = match (h12, now.hour12().0) {
        (false, _) => "",
        (true, false) => "AM",
        (true, true) => "PM",
    };
    (now.format(format).to_string(), suffix)
}

/// Draws centered text, with a small suffix after its bottom right corner.
fn big_text(ui: &egui::Ui, text: String, suffix: &str, size: f32, color: Color32) {
    let layout = |text: String, size: f32| {
        let font = FontId::monospace((size / 2.0).floor() * 2.0);
        ui.painter().layout_no_wrap(text, font, color)
    };
    let center = ui.max_rect().center();
    let text = layout(text, size);
    if suffix.is_empty() {
        let pos = center - text.size() / 2.0;
        ui.painter().galley(pos, text, color);
        return;
    }
    let suffix = layout(suffix.to_owned(), size * SUFFIX_SCALE);
    let gap = size * SUFFIX_GAP;
    let width = text.size().x + gap + suffix.size().x;
    let pos = center - egui::vec2(width, text.size().y) / 2.0;
    // level the visible bottoms, as the fonts leave different space below
    let drop = text.mesh_bounds.bottom() - suffix.mesh_bounds.bottom();
    let suffix_pos = pos + egui::vec2(text.size().x + gap, drop);
    ui.painter().galley(pos, text, color);
    ui.painter().galley(suffix_pos, suffix, color);
}

fn now_pm() -> bool {
    Local::now().hour12().0
}

/// Spot for the main button, `margin` above the bottom.
fn bottom(ui: &egui::Ui, w: f32, h: f32, margin: f32) -> egui::Rect {
    let r = ui.max_rect();
    egui::Rect::from_min_size(
        egui::pos2(r.center().x - w / 2.0, r.bottom() - margin - h),
        egui::vec2(w, h),
    )
}

fn beep() {
    use rodio::source::{SineWave, Source};
    let Ok((_stream, handle)) = rodio::OutputStream::try_default() else {
        return;
    };
    let Ok(sink) = rodio::Sink::try_new(&handle) else {
        return;
    };
    for _ in 0..3 {
        let tone = SineWave::new(880.0).take_duration(Duration::from_millis(400));
        sink.append(tone.amplify(0.3).delay(Duration::from_millis(200)));
    }
    sink.sleep_until_end();
}

impl App {
    fn start(&mut self, ctx: &Context) {
        let now = Local::now();
        let end = if self.until_tab {
            let mut clock = self.clock.trim().to_owned();
            if !clock.contains(':') {
                clock += ":00"; // a lone number is the hour
            }
            let parsed = if self.h12 {
                let text = format!(
                    "{clock} {}",
                    if self.pm.unwrap_or_else(now_pm) {
                        "PM"
                    } else {
                        "AM"
                    }
                );
                NaiveTime::parse_from_str(&text, "%I:%M %p")
            } else {
                NaiveTime::parse_from_str(&clock, "%H:%M")
            };
            let Ok(t) = parsed else {
                self.error = "Enter time as HH:MM";
                return;
            };
            let mut date = now.date_naive();
            if date
                .and_time(t)
                .and_local_timezone(Local)
                .earliest()
                .map_or(true, |d| d <= now)
            {
                date = date.succ_opt().unwrap();
            }
            let Some(d) = date.and_time(t).and_local_timezone(Local).earliest() else {
                self.error = "That time does not exist (DST)";
                return;
            };
            SystemTime::from(d)
        } else {
            match self.minutes.trim().parse::<u64>() {
                Ok(m @ 1..=5999) => SystemTime::now() + Duration::from_secs(m * 60),
                _ => {
                    self.error = if self.minutes.trim().is_empty() {
                        "Enter minutes"
                    } else {
                        "Enter minutes (1-5999)"
                    };
                    return;
                }
            }
        };
        self.error = "";
        let alarm = arm(ctx.clone(), end, self.sound.clone());
        self.timer = Some(Timer {
            end,
            paused: None,
            alarm,
            until: self.until_tab,
            seen_done: false,
        });
        self.shrink();
    }

    fn start_clock(&mut self) {
        self.error = "";
        self.show_clock = true;
        self.shrink();
    }

    fn shrink(&mut self) {
        if self.settings.auto_shrink {
            self.small_size = self.settings.shrunk_size;
        }
    }

    /// Whether a countdown or the clock is on, even if the settings cover it.
    fn running(&self) -> bool {
        self.timer.is_some() || self.show_clock
    }

    /// Whether to show the controls: the pointer is here and, in full screen, not idle.
    fn pointer_active(&mut self, ctx: &Context) -> bool {
        let (now, pos, clicked, full) = ctx.input(|i| {
            let (v, size) = (i.viewport(), i.screen_rect.size());
            // the monitor check catches full screen set by the system
            let full = v.maximized == Some(true)
                || v.fullscreen == Some(true)
                || v.monitor_size
                    .is_some_and(|m| size.x + 1.0 >= m.x && size.y + 1.0 >= m.y);
            // not any_down: the system can swallow the release after a window drag
            let clicked = i.pointer.any_pressed() || i.pointer.any_released();
            (i.time, i.pointer.latest_pos(), clicked, full)
        });
        if pos != self.pointer || clicked {
            self.pointer = pos;
            self.pointer_used = now;
        }
        let left = IDLE - (now - self.pointer_used);
        if pos.is_none() || !full {
            return pos.is_some();
        }
        if left > 0.0 {
            ctx.request_repaint_after(Duration::from_secs_f64(left));
        }
        left > 0.0
    }

    fn set_on_top(&mut self, ctx: &Context, on: bool) {
        if self.on_top == on {
            return;
        }
        self.on_top = on;
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if on {
            egui::WindowLevel::AlwaysOnTop
        } else {
            egui::WindowLevel::Normal
        }));
        if let Some(pinner) = &self.pinner {
            let _ = pinner.send(on);
        }
    }

    fn toggle_pause(&mut self, ctx: &Context) {
        let Some(t) = &mut self.timer else { return };
        if let Some(left) = t.paused.take() {
            t.end = SystemTime::now() + left;
            t.alarm = arm(ctx.clone(), t.end, self.sound.clone());
        } else if let Ok(left) = t.end.duration_since(SystemTime::now()) {
            t.paused = Some(left);
            t.alarm = Arc::new(());
        }
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        // with a color picker open, Escape only closes the picker
        let escape =
            ui.input(|i| i.key_pressed(egui::Key::Escape)) && !ui.memory(|m| m.any_popup_open());
        let h12 = self.h12;
        let s = &mut self.settings;
        ui.spacing_mut().item_spacing = egui::vec2(16.0, 6.0);
        ui.vertical_centered(|ui| ui.label(egui::RichText::new("Settings").size(30.0)));
        let tip = "Off removes the pause button, so you're not tempted to take a break.";
        row(ui, "Pausing", tip, |ui| {
            if tab(ui, "On", !s.no_pause) {
                s.no_pause = false;
            }
            if tab(ui, "Off", s.no_pause) {
                s.no_pause = true;
            }
        });
        row(ui, "Sound", "Plays a sound when the timer ends.", |ui| {
            if tab(ui, "On", s.sound) {
                s.sound = true;
            }
            if tab(ui, "Off", !s.sound) {
                s.sound = false;
            }
        });
        row(ui, "Show seconds", "", |ui| {
            if tab(ui, "On", s.seconds) {
                s.seconds = true;
            }
            if tab(ui, "Off", !s.seconds) {
                s.seconds = false;
            }
        });
        let tip =
            "Starting a timer or the clock shrinks the window to the size you last shrank it to.";
        row(ui, "Reuse size", tip, |ui| {
            if tab(ui, "On", s.auto_shrink) {
                s.auto_shrink = true;
            }
            if tab(ui, "Off", !s.auto_shrink) {
                s.auto_shrink = false;
            }
        });
        let tip = "Keeps a started timer or clock above all other windows.";
        row(ui, "Stay on top", tip, |ui| {
            if tab(ui, "On", s.on_top) {
                s.on_top = true;
            }
            if tab(ui, "Off", !s.on_top) {
                s.on_top = false;
            }
        });
        row(ui, "Clock", "", |ui| {
            if tab(ui, "AM/PM", h12) {
                s.h12 = Some(true);
            }
            if tab(ui, "24h", !h12) {
                s.h12 = Some(false);
            }
        });
        row(ui, "Opacity", "", |ui| {
            // solid rail and handle, so the slider shows in the two-color theme
            let fg = ui.visuals().text_color();
            let w = &mut ui.visuals_mut().widgets;
            for state in [&mut w.inactive, &mut w.hovered, &mut w.active] {
                state.bg_fill = fg;
            }
            ui.vertical(|ui| {
                ui.add_space(5.0); // level with the label
                ui.add(egui::Slider::new(&mut s.opacity, 0..=100).show_value(false));
            });
        });
        row(ui, "Colors", "", |ui| {
            ui.spacing_mut().interact_size = egui::vec2(44.0, 26.0);
            for (color, tip) in [(&mut s.bg, "Background color"), (&mut s.fg, "Font color")] {
                // the picker popup needs egui's normal colors, not the two-color theme
                let themed = ui.ctx().style().visuals.clone();
                ui.ctx().set_visuals(egui::Visuals::dark());
                let swatch = color_button(ui, color);
                ui.ctx().set_visuals(themed);
                // outline, so a swatch in the background color stays visible
                let line = egui::Stroke::new(1.0_f32, ui.visuals().text_color());
                ui.painter().rect_stroke(swatch.rect, 2.0_f32, line);
                hover_tip(swatch, tip);
            }
        });
        let back = egui::Button::new(egui::RichText::new("Back").size(22.0));
        let spot = bottom(ui, 100.0, 36.0, 10.0);
        if ui.put(spot, back).clicked() || escape {
            self.show_settings = false;
        }
        // in the corner, level with Back
        let corner = egui::pos2(ui.max_rect().left() + 10.0, spot.top());
        let spot = egui::Rect::from_min_size(corner, egui::Vec2::splat(spot.height()));
        let link = ui.allocate_rect(spot, egui::Sense::click());
        let link = link.on_hover_cursor(egui::CursorIcon::PointingHand);
        let fg = ui.visuals().text_color();
        if link.hovered() {
            // same highlight as the tabs
            ui.painter()
                .rect_filled(spot.expand(4.0), 4.0, fg.gamma_multiply(0.18));
        }
        ui.painter().text(
            spot.center(),
            Align2::CENTER_CENTER,
            egui::special_emojis::GITHUB,
            FontId::proportional(34.0),
            fg,
        );
        if link.clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(REPO));
        }
    }

    fn start_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(36.0);
        let slash = egui::pos2(ui.max_rect().center().x, ui.cursor().top() + 15.0);
        ui.painter().text(
            slash,
            Align2::CENTER_CENTER,
            "/",
            FontId::proportional(28.0),
            ui.visuals().text_color(),
        );
        ui.columns(2, |c| {
            c[0].with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                ui.add_space(40.0);
                if tab(ui, "Duration", !self.until_tab) {
                    self.until_tab = false;
                    self.error = "";
                }
            });
            c[1].horizontal(|ui| {
                ui.add_space(45.0);
                if tab(ui, "Until", self.until_tab) {
                    self.until_tab = true;
                    self.error = "";
                }
            });
        });
        ui.add_space(28.0);
        let (edit, enter) = ui
            .vertical_centered(|ui| {
                ui.add_space(28.0);
                let text = if self.until_tab {
                    &mut self.clock
                } else {
                    &mut self.minutes
                };
                let size = egui::vec2(ui.available_width(), 58.0);
                let layout = egui::Layout::left_to_right(egui::Align::Center);
                let edit = ui
                    .allocate_ui_with_layout(size, layout, |ui| {
                        ui.add_space((ui.available_width() - 148.0) / 2.0);
                        let edit = ui.add(
                            egui::TextEdit::singleline(text)
                                .char_limit(if self.until_tab { 5 } else { 4 }) // "HH:MM", "5999"
                                .font(FontId::proportional(36.0))
                                .horizontal_align(egui::Align::Center)
                                .frame(false)
                                .desired_width(140.0),
                        );
                        let fg = ui.visuals().text_color();
                        ui.painter().hline(
                            edit.rect.x_range(),
                            edit.rect.bottom(),
                            egui::Stroke::new(2.0_f32, fg),
                        );
                        if text.is_empty() {
                            ui.painter().text(
                                edit.rect.center(),
                                Align2::CENTER_CENTER,
                                if self.until_tab { "HH:MM" } else { "15" },
                                FontId::proportional(36.0),
                                fg.gamma_multiply(0.4),
                            );
                        }
                        if !self.until_tab {
                            ui.label(egui::RichText::new("min").size(24.0));
                        } else if self.h12 {
                            let pm = self.pm.unwrap_or_else(now_pm);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                if tab_sized(ui, "AM", !pm, 18.0) {
                                    self.pm = Some(false);
                                }
                                if tab_sized(ui, "PM", pm, 18.0) {
                                    self.pm = Some(true);
                                }
                            });
                        }
                        edit
                    })
                    .inner;
                ui.label(self.error);
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                (edit, enter)
            })
            .inner;
        // the two colors swapped, to stand out from the other buttons
        let (bg, fg) = (ui.visuals().panel_fill, ui.visuals().text_color());
        let text = egui::RichText::new("Start").size(24.0).color(bg);
        let button = egui::Button::new(text).fill(fg);
        if ui.put(bottom(ui, 150.0, 44.0, 30.0), button).clicked() || enter {
            self.start(ui.ctx());
            if !self.error.is_empty() {
                edit.request_focus(); // keep typing after a rejected time
            }
        }
    }
}

/// A settings row. `tip` shows on hover, unless it is empty.
fn row(ui: &mut egui::Ui, label: &str, tip: &str, add: impl FnOnce(&mut egui::Ui)) {
    let scope = ui.scope(|ui| {
        ui.columns(2, |c| {
            let label = c[0].with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                ui.label(egui::RichText::new(label).size(24.0)).rect
            });
            label.inner.union(c[1].horizontal(add).response.rect)
        })
    });
    if !tip.is_empty() {
        // added after the row: egui ignores hover on what lies under a clickable widget
        // only the row's contents, as the tip opens at the left edge of the hovered area
        let id = scope.response.id.with("tip");
        let hover = ui.interact(scope.inner, id, egui::Sense::hover());
        hover_tip(hover, tip);
    }
}

fn hover_tip(response: egui::Response, tip: &str) {
    response.on_hover_ui(|ui| {
        ui.set_max_width(260.0); // fits the smallest window
        ui.label(egui::RichText::new(tip).size(16.0));
    });
}

fn tab(ui: &mut egui::Ui, label: &str, on: bool) -> bool {
    tab_sized(ui, label, on, 24.0)
}

fn tab_sized(ui: &mut egui::Ui, label: &str, on: bool, size: f32) -> bool {
    let fg = ui.visuals().text_color();
    let galley = ui
        .painter()
        .layout_no_wrap(label.into(), FontId::proportional(size), fg);
    let (rect, response) =
        ui.allocate_exact_size(galley.size() + egui::vec2(2.0, 6.0), egui::Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.hovered() {
        ui.painter().rect_filled(
            rect.expand2(egui::vec2(6.0, 1.0)),
            4.0,
            fg.gamma_multiply(0.18),
        );
    }
    ui.painter().galley(rect.min, galley.clone(), fg);
    if on {
        // egui has no bold font built in: draw twice, slightly offset
        ui.painter()
            .galley(rect.min + egui::vec2(0.8, 0.0), galley, fg);
        ui.painter().hline(
            rect.x_range(),
            rect.bottom() - 2.0,
            egui::Stroke::new(2.0_f32, fg),
        );
    }
    response.clicked()
}

fn readable_fg(bg: [u8; 3], fg: [u8; 3]) -> [u8; 3] {
    let [dr, dg, db] = [
        bg[0] as f32 - fg[0] as f32,
        bg[1] as f32 - fg[1] as f32,
        bg[2] as f32 - fg[2] as f32,
    ];
    let dist = (0.299 * dr * dr + 0.587 * dg * dg + 0.114 * db * db).sqrt();
    if dist < 22.0 {
        let luma = 0.299 * bg[0] as f32 + 0.587 * bg[1] as f32 + 0.114 * bg[2] as f32;
        if luma > 128.0 {
            [0; 3]
        } else {
            [255; 3]
        }
    } else {
        fg
    }
}

/// Everything is drawn with just the two user colors.
fn theme(bg: Color32, fg: Color32) -> egui::Visuals {
    let mut v = egui::Visuals::dark();
    v.override_text_color = Some(fg);
    v.panel_fill = bg;
    v.window_fill = bg;
    v.extreme_bg_color = bg;
    v.window_stroke = egui::Stroke::new(1.0_f32, fg);
    v.window_shadow = egui::Shadow::NONE;
    v.popup_shadow = egui::Shadow::NONE;
    v.selection.bg_fill = fg.gamma_multiply(0.35);
    v.selection.stroke = egui::Stroke::new(2.0_f32, fg);
    v.text_cursor.stroke = egui::Stroke::new(2.0_f32, fg);
    v.hyperlink_color = fg;
    v.interact_cursor = Some(egui::CursorIcon::PointingHand);
    let w = &mut v.widgets;
    for (state, width) in [
        (&mut w.noninteractive, 1.0_f32),
        (&mut w.inactive, 1.0),
        (&mut w.hovered, 2.0),
        (&mut w.active, 2.0),
        (&mut w.open, 2.0),
    ] {
        state.bg_fill = bg;
        state.weak_bg_fill = bg;
        state.bg_stroke = egui::Stroke::new(width, fg);
        state.fg_stroke = egui::Stroke::new(1.5_f32, fg);
    }
    v
}

/// Own title bar, shown on hover.
fn title_bar(ctx: &Context) {
    use egui::ViewportCommand as Cmd;
    egui::Area::new(Id::new("title"))
        .fixed_pos(egui::Pos2::ZERO)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            let size = egui::vec2(ctx.screen_rect().width(), 30.0);
            let (rect, bar) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
            let (bg, fg) = (ui.visuals().panel_fill, ui.visuals().text_color());
            ui.painter().rect_filled(rect, 0.0, bg);
            if rect.width() >= 260.0 {
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    "timergo",
                    FontId::proportional(16.0),
                    fg,
                );
            }
            if bar.drag_started_by(egui::PointerButton::Primary) {
                ctx.send_viewport_cmd(Cmd::StartDrag);
            }
            let line = egui::Stroke::new(1.5_f32, fg);
            for (i, x) in [18.0_f32, 50.0, 82.0].into_iter().enumerate() {
                let center = egui::pos2(rect.right() - x, rect.center().y);
                let hit = egui::Rect::from_center_size(center, egui::vec2(28.0, 26.0));
                let clicked = ui
                    .interact(hit, Id::new(("window-button", i)), egui::Sense::click())
                    .clicked();
                let icon = egui::Rect::from_center_size(center, egui::vec2(10.0, 10.0));
                match i {
                    0 => {
                        ui.painter()
                            .line_segment([icon.left_top(), icon.right_bottom()], line);
                        ui.painter()
                            .line_segment([icon.right_top(), icon.left_bottom()], line);
                        if clicked {
                            ctx.send_viewport_cmd(Cmd::Close);
                        }
                    }
                    1 => {
                        ui.painter().rect_stroke(icon, 0.0_f32, line);
                        let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                        if clicked {
                            ctx.send_viewport_cmd(Cmd::Maximized(!max));
                        }
                    }
                    _ => {
                        ui.painter().hline(icon.x_range(), center.y, line);
                        if clicked {
                            ctx.send_viewport_cmd(Cmd::Minimized(true));
                        }
                    }
                }
            }
        });
}

/// Undecorated windows need their own resize edges.
fn resize_edges(ctx: &Context) {
    use egui::{viewport::ResizeDirection as D, CursorIcon as C};
    let Some(p) = ctx.input(|i| i.pointer.hover_pos()) else {
        return;
    };
    let r = ctx.screen_rect().shrink(5.0);
    let (dir, icon) = match (
        p.x < r.left(),
        p.x > r.right(),
        p.y < r.top(),
        p.y > r.bottom(),
    ) {
        (true, _, true, _) => (D::NorthWest, C::ResizeNorthWest),
        (_, true, true, _) => (D::NorthEast, C::ResizeNorthEast),
        (true, _, _, true) => (D::SouthWest, C::ResizeSouthWest),
        (_, true, _, true) => (D::SouthEast, C::ResizeSouthEast),
        (true, ..) => (D::West, C::ResizeWest),
        (_, true, ..) => (D::East, C::ResizeEast),
        (_, _, true, _) => (D::North, C::ResizeNorth),
        (.., true) => (D::South, C::ResizeSouth),
        _ => return,
    };
    ctx.set_cursor_icon(icon);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
    }
}

/// Area that picks a point by click or drag, painted with a gradient and a marker at `value`.
fn gradient(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    value: &mut egui::Vec2, // 0..=1 from the top left
    color_at: impl Fn(f32, f32) -> Color32,
) {
    const N: u32 = 36;
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
    if let Some(p) = response.interact_pointer_pos() {
        *value = ((p - rect.min) / size).clamp(egui::Vec2::ZERO, egui::vec2(1.0, 1.0));
    }
    let mut mesh = egui::Mesh::default();
    for y in 0..=N {
        for x in 0..=N {
            let (tx, ty) = (x as f32 / N as f32, y as f32 / N as f32);
            let pos = rect.min + egui::vec2(tx, ty) * size;
            mesh.colored_vertex(pos, color_at(tx, ty));
            if x < N && y < N {
                let i = y * (N + 1) + x;
                mesh.add_triangle(i, i + 1, i + N + 1);
                mesh.add_triangle(i + 1, i + N + 2, i + N + 1);
            }
        }
    }
    ui.painter().add(mesh);
    let marker = rect.min + *value * size;
    for (radius, color) in [(6.0, Color32::BLACK), (5.0, Color32::WHITE)] {
        let line = egui::Stroke::new(1.5_f32, color);
        ui.painter().circle_stroke(marker, radius, line);
    }
}

/// Color swatch that opens a picker. egui's own one has extra buttons that can't be hidden.
fn color_button(ui: &mut egui::Ui, rgb: &mut [u8; 3]) -> egui::Response {
    let id = ui.auto_id_with("color");
    let (rect, button) = ui.allocate_exact_size(ui.spacing().interact_size, egui::Sense::click());
    let [r, g, b] = *rgb;
    ui.painter()
        .rect_filled(rect, 2.0_f32, Color32::from_rgb(r, g, b));
    if button.clicked() {
        ui.memory_mut(|m| m.toggle_popup(id));
    }
    if !ui.memory(|m| m.is_popup_open(id)) {
        return button;
    }

    let area = egui::Area::new(id)
        .order(egui::Order::Foreground)
        .fixed_pos(rect.max)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                // remembered, so the hue survives passing through gray or black
                let mut c = ui
                    .data(|d| d.get_temp::<HsvaGamma>(id))
                    .filter(|&c| Hsva::from(c).to_srgb() == *rgb)
                    .unwrap_or_else(|| Hsva::from_srgb(*rgb).into());

                let mut sv = egui::vec2(c.s, 1.0 - c.v);
                gradient(ui, egui::Vec2::splat(275.0), &mut sv, |s, y| {
                    HsvaGamma { s, v: 1.0 - y, ..c }.into()
                });
                (c.s, c.v) = (sv.x, 1.0 - sv.y);

                let mut hue = egui::vec2(c.h, 0.5);
                gradient(ui, egui::vec2(275.0, 18.0), &mut hue, |h, _| {
                    HsvaGamma {
                        h,
                        s: 1.0,
                        v: 1.0,
                        a: 1.0,
                    }
                    .into()
                });
                c.h = hue.x;
                *rgb = Hsva::from(c).to_srgb();

                ui.horizontal(|ui| {
                    for (value, prefix) in rgb.iter_mut().zip(["R ", "G ", "B "]) {
                        ui.add(egui::DragValue::new(value).speed(0.5).prefix(prefix));
                    }
                });
                ui.data_mut(|d| d.insert_temp(id, c));
            });
        })
        .response;

    let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
    if !button.clicked() && (escape || area.clicked_elsewhere()) {
        ui.memory_mut(|m| m.close_popup());
    }
    button
}

/// Returns false once closed.
fn update_popup(ctx: &Context) -> bool {
    let mut open = true;
    let margin = 12.0;
    let frame = egui::Frame::window(&ctx.style()).rounding(0.0);
    egui::Window::new("Update")
        .title_bar(false) // own one, as egui's close button has no outline
        .frame(frame.inner_margin(margin))
        .anchor(Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .resizable(false)
        .show(ctx, |ui| {
            ui.set_width(334.0);
            let size = egui::vec2(ui.available_width(), 28.0);
            let (bar, _) = ui.allocate_exact_size(size, egui::Sense::hover());
            let fg = ui.visuals().text_color();
            let title = FontId::proportional(22.0);
            ui.painter()
                .text(bar.center(), Align2::CENTER_CENTER, "Update", title, fg);
            let close = egui::Rect::from_min_max(bar.right_top() - egui::vec2(28.0, 0.0), bar.max);
            if ui.put(close, egui::Button::new("")).clicked() {
                open = false;
            }
            let icon = close.shrink(8.5);
            let line = egui::Stroke::new(1.5_f32, fg);
            ui.painter()
                .line_segment([icon.left_top(), icon.right_bottom()], line);
            ui.painter()
                .line_segment([icon.right_top(), icon.left_bottom()], line);
            // edge to edge, which is outside of what the contents may paint on
            let painter = ctx.layer_painter(ui.layer_id());
            painter.hline(
                bar.x_range().expand(margin),
                painter.round_to_pixel(bar.bottom() + margin) + 0.5 / ctx.pixels_per_point(),
                ui.visuals().window_stroke,
            );
            ui.add_space(margin * 2.0 - ui.spacing().item_spacing.y);

            ui.label(
                egui::RichText::new("There's a new version of timergo. Just install it again over the current one at")
                    .size(16.0),
            );
            let address = LATEST.trim_start_matches("https://");
            let link = egui::RichText::new(address).size(16.0).underline();
            ui.hyperlink_to(link, LATEST);
        });
    open
}

fn corner(ctx: &Context, id: &str, align: Align2, add: impl FnOnce(&mut egui::Ui)) {
    let mut offset = egui::vec2(-align.x().to_sign(), -align.y().to_sign()) * 8.0;
    if align == Align2::CENTER_TOP {
        offset.y = 38.0;
    }
    egui::Area::new(Id::new(id))
        .anchor(align, offset)
        .show(ctx, |ui| {
            // bigger hit targets, a bit tighter in a narrow window
            let narrow = ctx.screen_rect().width() < 240.0;
            ui.spacing_mut().button_padding = if narrow {
                egui::vec2(7.0, 5.0)
            } else {
                egui::vec2(12.0, 7.0)
            };
            if let Some(font) = ui.style_mut().text_styles.get_mut(&egui::TextStyle::Button) {
                font.size = if narrow { 15.0 } else { 17.0 };
            }
            ui.horizontal(add);
        });
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.settings);
    }

    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4] // the panel paints the background, with the chosen opacity
    }

    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        let [r, g, b] = self.settings.bg;
        let [fr, fg, fb] = readable_fg(self.settings.bg, self.settings.fg);
        ctx.set_visuals(theme(
            Color32::from_rgb(r, g, b),
            Color32::from_rgb(fr, fg, fb),
        ));
        let active = self.pointer_active(ctx);
        if active {
            title_bar(ctx);
        }
        self.h12 = self.settings.h12.unwrap_or(true);
        self.sound.store(self.settings.sound, Relaxed);
        if self.settings.no_pause && self.timer.as_ref().is_some_and(|t| t.paused.is_some()) {
            self.toggle_pause(ctx);
        }

        let left = self.timer.as_ref().map(|t| {
            t.paused
                .unwrap_or_else(|| t.end.duration_since(SystemTime::now()).unwrap_or_default())
        });
        let done = left.is_some_and(|d| d.is_zero());
        if let Some(t) = &mut self.timer {
            if done && !t.seen_done {
                t.seen_done = true;
                self.show_settings = false; // make the flashing visible
            }
        }
        if self.running() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        let screen = ctx.screen_rect();
        // very small window: let the numbers fill almost all of it
        let tiny = !self.show_settings
            && self.running()
            && (screen.width() < 260.0 || screen.height() < 150.0);
        let frame = egui::Frame::none()
            .fill(Color32::from_rgba_unmultiplied(
                r,
                g,
                b,
                (self.settings.opacity.min(100) as u32 * 255 / 100) as u8,
            ))
            .inner_margin(if tiny { 2.0 } else { 8.0 });
        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
            if self.show_settings {
                ui.add_space(30.0);
                self.settings_ui(ui);
            } else if self.running() {
                let with_seconds = self.settings.seconds;
                let (text, suffix) = match left {
                    Some(left) => (countdown_text(left, with_seconds), ""),
                    None => clock_text(self.h12, with_seconds),
                };
                let mut width_per_size = text.len() as f32 * 0.6 + if tiny { 0.05 } else { 0.2 };
                if !suffix.is_empty() {
                    width_per_size += suffix.len() as f32 * 0.6 * SUFFIX_SCALE + SUFFIX_GAP;
                }
                let rect = ui.max_rect();
                let size = (rect.width() / width_per_size)
                    .min(rect.height() * if tiny { 0.95 } else { 0.6 })
                    .min(600.0);
                let ms = SystemTime::UNIX_EPOCH
                    .elapsed()
                    .unwrap_or_default()
                    .as_millis();
                if !done || ms / 500 % 2 == 0 {
                    big_text(ui, text, suffix, size, Color32::from_rgb(fr, fg, fb));
                }
            } else {
                self.start_ui(ui);
            }
        });

        resize_edges(ctx);
        if !active {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }

        use egui::ViewportCommand as Cmd;
        let compact = self.running() && !self.show_settings;
        self.set_on_top(ctx, compact && self.settings.on_top);
        let current = ctx.screen_rect().size();
        let is_small = current.x < FULL_MIN.x || current.y < FULL_MIN.y;
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        if self.compact != Some(compact) {
            if compact {
                ctx.send_viewport_cmd(Cmd::MinInnerSize(egui::vec2(130.0, 70.0)));
                if maximized && self.small_size.is_some() {
                    ctx.send_viewport_cmd(Cmd::Maximized(false));
                }
            } else {
                ctx.send_viewport_cmd(Cmd::MinInnerSize(FULL_MIN));
                if is_small {
                    self.small_size = self.running().then_some(current);
                    ctx.send_viewport_cmd(Cmd::InnerSize(current.max(FULL_MIN)));
                }
            }
            self.compact = Some(compact);
        } else if compact && !done && !maximized && self.small_size.is_none() {
            // only while running: enlarging a finished timer must not count
            self.settings.shrunk_size = is_small.then_some(current);
        }
        // a maximized window ignores size requests, so wait until it is restored
        if compact && !maximized {
            if let Some(size) = self.small_size.take() {
                ctx.send_viewport_cmd(Cmd::InnerSize(size));
            }
        }
        if self.show_settings {
            return;
        }
        if !self.running() {
            corner(ctx, "bl", Align2::LEFT_BOTTOM, |ui| {
                if ui.button("Clock").clicked() {
                    self.start_clock();
                }
            });
            corner(ctx, "br", Align2::RIGHT_BOTTOM, |ui| {
                if ui.button("Settings").clicked() {
                    self.show_settings = true;
                }
            });
            if self.update.load(Relaxed) && !update_popup(ctx) {
                self.update.store(false, Relaxed);
            }
            return;
        }
        if !active {
            return;
        }

        let screen = ctx.screen_rect();
        let narrow = screen.width() < 240.0;
        if let Some(t) = &self.timer {
            let (until, end, paused) = (t.until, t.end, t.paused.is_some());
            if until && screen.height() >= 120.0 {
                corner(ctx, "top", Align2::CENTER_TOP, |ui| {
                    let format = if self.h12 { "%-I:%M %p" } else { "%H:%M" };
                    ui.label(format!(
                        "Until {}",
                        DateTime::<Local>::from(end).format(format)
                    ));
                });
            }
            if !self.settings.no_pause && !until && !done {
                corner(ctx, "bl", Align2::LEFT_BOTTOM, |ui| {
                    let label = match (paused, narrow) {
                        (true, false) => "Resume",
                        (false, false) => "Pause",
                        (true, true) => "▶",
                        (false, true) => "⏸",
                    };
                    if ui.button(label).clicked() {
                        self.toggle_pause(ctx);
                    }
                });
            }
        }
        corner(ctx, "br", Align2::RIGHT_BOTTOM, |ui| {
            if ui.button(if narrow { "⏹" } else { "Stop" }).clicked() {
                self.timer = None;
                self.show_clock = false;
            }
            if ui.button(if narrow { "⚙" } else { "Settings" }).clicked() {
                self.show_settings = true;
            }
        });
    }
}

fn main() -> eframe::Result {
    #[allow(unused_mut)]
    let mut pinner = None;
    // Prefer X11 on Linux: Wayland has no way for an app to stay on top. Also, COSMIC reports
    // every Wayland window as tiled, so winit refuses to resize it from code.
    #[cfg(target_os = "linux")]
    {
        let set = |name| std::env::var_os(name).filter(|v| !v.is_empty());
        if set("XDG_CURRENT_DESKTOP").is_some_and(|d| d == "COSMIC") {
            pinner = set("WAYLAND_DISPLAY").map(|display| cosmic::pinner(&display));
        }
        if set("DISPLAY").is_some() {
            std::env::remove_var("WAYLAND_DISPLAY");
            std::env::remove_var("WAYLAND_SOCKET");
        }
    }
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/timergo.png"))
        .expect("the built-in icon is a valid PNG");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("timergo")
            .with_icon(icon)
            .with_decorations(false)
            .with_transparent(true)
            .with_inner_size(FULL_MIN)
            .with_min_inner_size(FULL_MIN),
        ..Default::default()
    };
    eframe::run_native(
        "timergo",
        options,
        Box::new(|cc| {
            let settings = cc
                .storage
                .and_then(|s| eframe::get_value(s, eframe::APP_KEY))
                .unwrap_or_default();
            Ok(Box::new(App {
                settings,
                pinner,
                update: check_update(cc.egui_ctx.clone()),
                ..Default::default()
            }))
        }),
    )
}
