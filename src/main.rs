use eframe::egui;
#[cfg(test)]
use lab_plot::plots::{MAX_POINTS, PlotCommand};
use lab_plot::{
    integration::{ControlSender, EVENTS_PER_FRAME, Integration, Phase},
    plot_display::{measurement_time, show_panes},
    plots::PlotState,
    steel_api::{register_lab_functions, register_plot_functions, register_ui_functions},
    tcp_client::{Reading, ScalarValue},
};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use steel::steel_vm::engine::Engine;
mod control_panel_display;
mod repl;
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod test_support;

struct LabPlot {
    repl: repl::Repl,
    repl_visible: bool,
    journal_visible: bool,
    connection: Integration,
    plots: PlotState,
}

fn register_application_api(engine: &mut Engine, sender: ControlSender) {
    register_plot_functions(engine, sender.clone());
    register_lab_functions(engine, sender.clone());
    register_ui_functions(engine, sender);
}

impl LabPlot {
    fn new(preload_scripts: Vec<PathBuf>) -> Self {
        let connection = Integration::default();
        let sender = connection.sender();
        let repl =
            repl::Repl::with_measurements(preload_scripts, Some(sender.clone()), move |engine| {
                register_application_api(engine, sender);
            });

        Self {
            repl,
            repl_visible: false,
            journal_visible: false,
            connection,
            plots: PlotState::default(),
        }
    }
}

impl eframe::App for LabPlot {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.update_logic(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.show_ui(ui);
    }
}

impl LabPlot {
    fn update_logic(&mut self, ctx: &egui::Context) {
        if self.repl.poll() {
            self.repl_visible = true;
        }
        // A callback's admitted UI commands precede its completion, even if
        // the worker finishes while this update is starting.
        let processed = self.connection.update(&mut self.plots);
        if let Some(completion) = self.repl.take_callback_completion() {
            self.connection.controls.complete(completion);
            self.repl.callback_applied();
        }
        // eframe can run just App::logic for a hidden root viewport.
        if self.repl.handle_close_request(ctx) {
            self.repl.begin_close();
            self.connection.begin_close();
            let command = if self.connection.is_closed() {
                egui::ViewportCommand::Close
            } else {
                egui::ViewportCommand::CancelClose
            };
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, command);
        } else if processed == EVENTS_PER_FRAME {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        } else {
            ctx.request_repaint_after_for(Duration::from_millis(50), egui::ViewportId::ROOT);
        }
    }

    fn show_ui(&mut self, ui: &mut egui::Ui) {
        self.repl.show_close_dialog(ui);
        egui::CentralPanel::default().show(ui, |ui| {
            main_menu(
                ui,
                self.connection.phase(),
                &mut self.repl_visible,
                &mut self.journal_visible,
                &mut self.connection.controls.visible,
            );
            stream_warning(ui, &self.connection);

            show_panes(ui, &self.plots);
        });

        if self.repl_visible {
            let ctx = ui.ctx().clone();

            ctx.show_viewport_immediate(
                egui::ViewportId::from_hash_of("steel_repl"),
                egui::ViewportBuilder::default()
                    .with_title("Steel")
                    .with_inner_size([800.0, 640.0])
                    .with_min_inner_size([520.0, 440.0]),
                |ui, _class| {
                    if ui.ctx().input(|i| i.viewport().close_requested()) {
                        self.repl_visible = false;
                        return;
                    }

                    egui::CentralPanel::default().show(ui, |ui| {
                        self.repl.ui(ui);
                    });
                },
            );
        }

        if self.journal_visible {
            ui.ctx().show_viewport_immediate(
                egui::ViewportId::from_hash_of("tcp_journal"),
                egui::ViewportBuilder::default()
                    .with_title("Journal - TCP / WebSocket")
                    .with_inner_size([760.0, 560.0])
                    .with_min_inner_size([400.0, 280.0]),
                |ui, _class| {
                    journal_viewport_ui(
                        ui,
                        &self.connection,
                        &self.plots,
                        &mut self.journal_visible,
                    )
                },
            );
        }

        if self.connection.controls.visible {
            use control_panel_display::{Action, View};
            let measurements = self.connection.indicator_measurements();
            let (scenario, pending) = self.repl.scenario_view();
            let view = View {
                busy: self.repl.is_busy(),
                measurements: &measurements,
                scenario: Some((&scenario, pending)),
                now: Instant::now(),
            };
            match control_panel_display::show(ui.ctx(), &mut self.connection.controls, &view) {
                Some(Action::Invoke(id, args)) => {
                    self.repl.invoke(id, args);
                }
                Some(Action::Cancel(id)) => {
                    self.repl.request_scenario_cancel(id);
                }
                None => (),
            }
        }
    }

    #[cfg(test)]
    fn update_ui(&mut self, ui: &mut egui::Ui) {
        self.update_logic(ui.ctx());
        self.show_ui(ui);
    }
}

fn main_menu(
    ui: &mut egui::Ui,
    phase: Phase,
    repl_visible: &mut bool,
    journal_visible: &mut bool,
    controls_visible: &mut bool,
) {
    ui.horizontal(|ui| {
        let center_x = ui.available_rect_before_wrap().center().x;
        if ui.button("REPL").clicked() {
            *repl_visible = !*repl_visible;
        }
        if ui.button("Journal").clicked() {
            *journal_visible = true;
        }
        let color = match phase {
            Phase::Ready => egui::Color32::from_rgb(186, 230, 126),
            Phase::Stopped => ui.visuals().error_fg_color,
            Phase::Connecting | Phase::Stopping => ui.visuals().warn_fg_color,
        };
        let status = egui::RichText::new(phase.name().to_ascii_uppercase())
            .color(color)
            .strong();
        let galley = egui::WidgetText::from(status).into_galley(
            ui,
            Some(egui::TextWrapMode::Extend),
            f32::INFINITY,
            egui::TextStyle::Body,
        );
        // Keep narrow windows from placing the centered status over the buttons.
        let center_x = center_x.max(ui.next_widget_position().x + galley.size().x * 0.5);
        let rect = egui::Rect::from_center_size(
            egui::pos2(center_x, ui.min_rect().center().y),
            galley.size(),
        );
        ui.place(rect, egui::Label::new(galley));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Controls").clicked() {
                *controls_visible = !*controls_visible;
            }
        });
    });
}

fn stream_warning(ui: &mut egui::Ui, connection: &Integration) {
    if let Some(error) = &connection.stream_error {
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!(
                    "Stream stopped: {error}. Measurement continuity is not guaranteed."
                ))
                .color(ui.visuals().error_fg_color),
            )
            .wrap(),
        );
    }
}

fn journal_current_state(ui: &mut egui::Ui, connection: &Integration, plots: &PlotState) {
    ui.label(format!(
        "Connection {}: {}",
        connection.connection,
        connection.phase().name()
    ));
    if let Some(reason) = &connection.reason {
        ui.label(format!("Reason: {reason}"));
    }
    if connection.stream_error.is_some() {
        stream_warning(ui, connection);
    } else {
        let stream = match connection.phase() {
            Phase::Ready if connection.subscriptions.is_empty() => "Idle (no subscriptions)",
            Phase::Ready => "Listening for measurements",
            Phase::Connecting => "Waiting for connection",
            Phase::Stopping => "Stopping",
            Phase::Stopped => "Stopped",
        };
        ui.label(format!("Measurement stream: {stream}"));
    }

    ui.strong("Confirmed subscriptions");
    if connection.subscriptions.is_empty() {
        ui.weak("No confirmed subscriptions");
    }
    for key in &connection.subscriptions {
        ui.label(key);
    }

    let (booleans, errors) = {
        let measurements = connection.measurements();
        let mut booleans = Vec::new();
        let mut errors = Vec::new();
        for (_, entry) in measurements.iter() {
            match &entry.measurement.reading {
                Reading::Value {
                    value: ScalarValue::Boolean(value),
                    ..
                } => {
                    booleans.push((entry.measurement.clone(), *value));
                }
                Reading::Error(_) => errors.push(entry.measurement.clone()),
                _ => (),
            }
        }
        (booleans, errors)
    };
    ui.strong("Boolean signals");
    if booleans.is_empty() {
        ui.weak("No current Boolean observations");
    }
    for (measurement, value) in booleans {
        let key = &measurement.key;
        let timestamp = measurement.completed_at_unix_ms;
        let time = measurement_time(timestamp).unwrap_or_else(|| "invalid timestamp".into());
        ui.label(format!("{key}: {value}\n{time} ({timestamp} Unix ms)"));
    }

    ui.strong("Read errors");
    if errors.is_empty() {
        ui.weak("No read errors");
    }
    for measurement in errors {
        if let Reading::Error(error) = &measurement.reading {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("{}: {error}", measurement.key),
            );
        }
    }
    // Curve diagnostics also live in state, so they survive message eviction.
    for (name, series) in &plots.series {
        if let Some(error) = &series.error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Curve {name}: {error}"),
            );
        }
    }
}

fn journal_viewport_ui(
    ui: &mut egui::Ui,
    connection: &Integration,
    plots: &PlotState,
    visible: &mut bool,
) {
    if ui.input(|i| i.viewport().close_requested()) {
        *visible = false;
        return;
    }
    egui::CentralPanel::default().show(ui, |ui| {
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
        ui.heading("Current State");
        // Bound state height so a long subscription list cannot hide Messages.
        // Each area scrolls independently; short state leaves room for history.
        egui::ScrollArea::vertical()
            .id_salt("journal_current_state")
            .max_height(ui.available_height() * 0.45)
            .auto_shrink([false, true])
            .show(ui, |ui| journal_current_state(ui, connection, plots));
        ui.separator();
        ui.heading("Messages");
        ui.weak(format!(
            "Last {} entries; {} older entries evicted",
            lab_plot::integration::JOURNAL_CAPACITY,
            connection.evicted
        ));
        egui::ScrollArea::vertical()
            .id_salt("tcp_results")
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for entry in &connection.journal {
                    let mut text = egui::RichText::new(entry.text()).monospace();
                    if entry.is_error() {
                        text = text.color(ui.visuals().error_fg_color);
                    }
                    ui.add(egui::Label::new(text).wrap().selectable(true));
                    ui.separator();
                }
            });
    });
}

fn parse_preload_scripts(
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> Result<Vec<PathBuf>, String> {
    let mut args = args.into_iter();
    let mut scripts = Vec::new();
    while let Some(flag) = args.next() {
        if flag != "--preload-script" {
            return Err(format!(
                "Unknown argument: {}. Usage: lab-plot [--preload-script <path.scm>]...",
                flag.to_string_lossy()
            ));
        }
        let path = args
            .next()
            .filter(|path| !path.is_empty() && !path.to_string_lossy().starts_with("--"))
            .ok_or("--preload-script requires a file path")?;
        scripts.push(path.into());
    }
    Ok(scripts)
}

fn main() -> eframe::Result {
    let preload_scripts = match parse_preload_scripts(std::env::args_os().skip(1)) {
        Ok(scripts) => scripts,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([900.0, 600.0]),
        ..Default::default()
    };

    eframe::run_native(
        "lab-plot",
        options,
        Box::new(move |cc| {
            apply_mirage_theme(&cc.egui_ctx);
            Ok(Box::new(LabPlot::new(preload_scripts)))
        }),
    )
}

fn apply_mirage_theme(ctx: &egui::Context) {
    use egui::{Color32, Stroke, Visuals};

    let background = Color32::from_rgb(31, 36, 48);
    let surface = Color32::from_rgb(36, 41, 54);
    let text = Color32::from_rgb(204, 202, 194);
    let muted = Color32::from_rgb(112, 122, 140);
    let accent = Color32::from_rgb(255, 204, 102);
    let border = Color32::from_rgb(50, 56, 68);

    let mut visuals = Visuals::dark();

    visuals.panel_fill = background;
    visuals.window_fill = background;
    visuals.faint_bg_color = surface;
    visuals.extreme_bg_color = Color32::from_rgb(27, 32, 43);
    visuals.text_edit_bg_color = Some(background);
    visuals.code_bg_color = surface;

    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, text);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, text);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, accent);

    visuals.widgets.inactive.weak_bg_fill = surface;
    visuals.widgets.inactive.bg_fill = surface;
    visuals.widgets.hovered.weak_bg_fill = border;
    visuals.widgets.hovered.bg_fill = border;

    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, border);
    visuals.window_stroke = Stroke::new(1.0, border);

    visuals.weak_text_color = Some(muted);
    visuals.selection.bg_fill = Color32::from_rgb(57, 68, 88);
    visuals.selection.stroke = Stroke::new(1.0, accent);
    visuals.hyperlink_color = Color32::from_rgb(115, 208, 255);
    visuals.warn_fg_color = accent;
    visuals.error_fg_color = Color32::from_rgb(242, 135, 121);

    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals(visuals);

    ctx.all_styles_mut(|style| {
        style
            .text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(15.0));

        style
            .text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(15.0));

        style
            .text_styles
            .insert(egui::TextStyle::Monospace, egui::FontId::monospace(16.0));

        style
            .text_styles
            .insert(egui::TextStyle::Heading, egui::FontId::proportional(21.0));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preload_arguments_are_optional_ordered_and_require_paths() {
        let parse =
            |args: &[&str]| parse_preload_scripts(args.iter().map(std::ffi::OsString::from));
        assert!(parse(&[]).unwrap().is_empty());
        assert_eq!(
            parse(&["--preload-script", "scripts/база с пробелами.scm"]).unwrap(),
            vec![PathBuf::from("scripts/база с пробелами.scm")]
        );
        assert_eq!(
            parse(&[
                "--preload-script",
                "base.scm",
                "--preload-script",
                "experiment.scm"
            ])
            .unwrap(),
            vec![PathBuf::from("base.scm"), PathBuf::from("experiment.scm")]
        );
        for args in [
            vec!["--preload-script"],
            vec!["--preload-script", ""],
            vec!["--preload-script", "--preload-script", "file.scm"],
            vec!["--unknown"],
            vec!["file.scm"],
        ] {
            assert!(parse(&args).is_err(), "{args:?}");
        }
        let app = LabPlot::new(Vec::new());
        assert!(!app.repl_visible);
    }

    #[test]
    fn preload_error_reveals_repl_even_if_closed_during_startup() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = LabPlot::new(vec![dir.path().join("missing.scm")]);
        assert!(!app.repl_visible);
        let ctx = egui::Context::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !app.repl_visible {
            ctx.run_ui(Default::default(), |ui| app.update_ui(ui))
                .drop_without_applying_deltas();
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn repl_button_toggles_panel_on_each_click() {
        let ctx = egui::Context::default();
        let mut visible = false;
        let mut journal = false;
        let labels = draw_labels(&ctx, [800., 600.], |ui| {
            main_menu(ui, Phase::Stopped, &mut visible, &mut journal, &mut false);
        });
        let button = labels.iter().find(|t| t.galley.job.text == "REPL").unwrap();
        let pos = label_rect(button).center();
        for expected in [true, false, true] {
            for pressed in [true, false] {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        [800., 600.].into(),
                    )),
                    events: vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Default::default(),
                        },
                    ],
                    ..Default::default()
                };
                ctx.run_ui(input, |ui| {
                    main_menu(ui, Phase::Stopped, &mut visible, &mut journal, &mut false)
                })
                .drop_without_applying_deltas();
            }
            assert_eq!(visible, expected);
        }
    }

    fn painted_labels(shape: &egui::epaint::Shape, labels: &mut Vec<egui::epaint::TextShape>) {
        match shape {
            egui::epaint::Shape::Text(t) => labels.push(t.clone()),
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    painted_labels(shape, labels);
                }
            }
            _ => (),
        }
    }

    fn draw_text(ctx: &egui::Context, size: [f32; 2], draw: impl FnMut(&mut egui::Ui)) -> String {
        draw_labels(ctx, size, draw)
            .iter()
            .map(|t| format!("{}\n", t.galley.job.text))
            .collect()
    }

    fn draw_labels(
        ctx: &egui::Context,
        size: [f32; 2],
        mut draw: impl FnMut(&mut egui::Ui),
    ) -> Vec<egui::epaint::TextShape> {
        let mut labels = Vec::new();
        for _ in 0..2 {
            // A second frame settles scroll area layout.
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size.into())),
                ..Default::default()
            };
            let output = ctx.run_ui(input, &mut draw);
            labels.clear();
            for shape in &output.shapes {
                painted_labels(&shape.shape, &mut labels);
            }
            output.drop_without_applying_deltas();
        }
        labels
    }

    fn label_rect(label: &egui::epaint::TextShape) -> egui::Rect {
        egui::Rect::from_min_size(label.pos, label.galley.size())
    }

    #[test]
    fn menu_status_is_centered_colored_and_uses_normal_font_on_the_button_row() {
        let ctx = egui::Context::default();
        apply_mirage_theme(&ctx);
        for width in [400.0, 900.0] {
            for (phase, name, color) in [
                (
                    Phase::Ready,
                    "READY",
                    egui::Color32::from_rgb(186, 230, 126),
                ),
                (
                    Phase::Stopped,
                    "STOPPED",
                    egui::Color32::from_rgb(242, 135, 121),
                ),
                (
                    Phase::Connecting,
                    "CONNECTING",
                    egui::Color32::from_rgb(255, 204, 102),
                ),
                (
                    Phase::Stopping,
                    "STOPPING",
                    egui::Color32::from_rgb(255, 204, 102),
                ),
            ] {
                let labels = draw_labels(&ctx, [width, 600.0], |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        main_menu(ui, phase, &mut false, &mut false, &mut false)
                    });
                });
                let status = labels.iter().find(|t| t.galley.job.text == name).unwrap();
                assert!((label_rect(status).center().x - width * 0.5).abs() < 1.0);
                for button in ["REPL", "Journal", "Controls"] {
                    let button = labels.iter().find(|t| t.galley.job.text == button).unwrap();
                    assert!(
                        (label_rect(status).center().y - label_rect(button).center().y).abs() < 1.0
                    );
                    assert!(!label_rect(status).intersects(label_rect(button)));
                    assert_eq!(
                        status.galley.job.sections[0].format.font_id.size,
                        button.galley.job.sections[0].format.font_id.size
                    );
                }
                assert_eq!(status.galley.job.sections[0].format.color, color);
            }
        }
    }

    fn journal_text(app: &mut LabPlot) -> String {
        assert!(app.journal_visible);
        draw_text(&egui::Context::default(), [900.0, 1100.0], |ui| {
            journal_viewport_ui(ui, &app.connection, &app.plots, &mut app.journal_visible);
        })
    }

    fn pump_app(ctx: &egui::Context, app: &mut LabPlot, done: impl Fn(&Integration) -> bool) {
        let deadline = std::time::Instant::now() + test_support::WAIT;
        loop {
            ctx.run_ui(Default::default(), |ui| app.update_ui(ui))
                .drop_without_applying_deltas();
            if done(&app.connection) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "GUI update timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn server_measurements_render_time_ticks_on_the_actual_main_plot() {
        use chrono::TimeZone;
        use lab_plot::tcp_client::Request;
        use serde_json::json;
        use test_support::*;

        let (address, server) = mock(move |mut socket| {
            hello(&mut socket);
            assert_eq!(
                read(&mut socket),
                json!({"id":2,"op":"subscribe","keys":["temperature"]})
            );
            send(
                &mut socket,
                json!({"id":2,"status":"ok","keys":["temperature"]}),
            );
            for offset in [0, 30_000, 60_000] {
                send(
                    &mut socket,
                    json!({"event":"measurement","status":"ok","key":"temperature","value":25.0,"unit":"degC","completed_at_unix_ms":1_794_565_335_123_u64 + offset}),
                );
            }
            until_closed(&mut socket);
        });
        let ctx = egui::Context::default();
        apply_mirage_theme(&ctx);
        let mut plot_id = egui::Id::NULL;
        draw_text(&ctx, [900.0, 600.0], |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                plot_id = ui.make_persistent_id("main_plot");
            });
        });
        let mut app = LabPlot::new(Vec::new());
        app.plots
            .apply(PlotCommand::Add {
                name: "Temperature".into(),
                unit: "degC".into(),
            })
            .unwrap();
        app.plots
            .apply(PlotCommand::Bind {
                name: "Temperature".into(),
                key: "temperature".into(),
            })
            .unwrap();
        let sender = app.connection.sender();
        sender.connect(address).unwrap();
        pump_app(&ctx, &mut app, |c| c.phase() == Phase::Ready);
        sender
            .request(Request::Subscribe {
                keys: vec!["temperature".into()],
            })
            .unwrap();
        let deadline = std::time::Instant::now() + WAIT;
        while app.plots.series["Temperature"].points.len() < 3 {
            draw_text(&ctx, [900.0, 600.0], |ui| app.update_ui(ui));
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let text = draw_text(&ctx, [900.0, 600.0], |ui| app.update_ui(ui));
        assert!(
            text.lines()
                .any(|line| chrono::NaiveTime::parse_from_str(line, "%H:%M:%S").is_ok()),
            "no time ticks: {text}"
        );
        let midnight = chrono::Local
            .with_ymd_and_hms(2026, 11, 13, 0, 0, 0)
            .single()
            .unwrap()
            .timestamp() as f64;
        for width in [400.0, 900.0] {
            for (start, span, dated) in [
                (midnight + 43_200.0, 60.0, false),
                (midnight + 46_800.0, 3600.0, false),
                (midnight + 50_400.0, 2.0, false),
                (midnight + 50_400.0, 0.2, false),
                (midnight - 30.0, 60.0, true),
                (midnight - 86_400.0, 172_800.0, true),
            ] {
                // The same bounds memory is changed by egui_plot's pan/zoom controls.
                let mut memory = egui_plot::PlotMemory::load(&ctx, plot_id).unwrap();
                memory.auto_bounds = false.into();
                memory.set_bounds(egui_plot::PlotBounds::from_min_max(
                    [start, 20.0],
                    [start + span, 30.0],
                ));
                memory.store(&ctx, plot_id);
                let labels = draw_labels(&ctx, [width, 600.0], |ui| app.update_ui(ui));
                let memory = egui_plot::PlotMemory::load(&ctx, plot_id).unwrap();
                let frame = *memory.transform().frame();
                let mut ticks: Vec<_> = labels
                    .iter()
                    .filter(|t| t.pos.y >= frame.bottom())
                    .collect();
                assert!(!ticks.is_empty(), "no ticks at width {width}, span {span}");
                ticks.sort_by(|a, b| a.pos.x.total_cmp(&b.pos.x));
                for tick in &ticks {
                    let text = &tick.galley.job.text;
                    let time = text.lines().last().unwrap();
                    assert!(
                        chrono::NaiveTime::parse_from_str(time, "%H:%M:%S%.f").is_ok(),
                        "unexpected X label: {text}"
                    );
                    assert_eq!(text.lines().count(), if dated { 2 } else { 1 }, "{text}");
                    if dated {
                        assert!(
                            chrono::NaiveDate::parse_from_str(
                                text.lines().next().unwrap(),
                                "%d.%m.%Y"
                            )
                            .is_ok()
                        );
                    }
                    let rect = label_rect(tick);
                    assert!(
                        rect.left() >= frame.left() && rect.right() <= frame.right(),
                        "clipped tick: {rect:?}, frame: {frame:?}"
                    );
                }
                for pair in ticks.windows(2) {
                    assert!(
                        !label_rect(pair[0]).intersects(label_rect(pair[1])),
                        "overlapping ticks"
                    );
                }
                let legend = labels
                    .iter()
                    .find(|t| t.galley.job.text == "Temperature [degC]")
                    .unwrap();
                assert!(legend.pos.x < frame.center().x);
                assert!((legend.pos.y - frame.top()).abs() < 40.0);
            }
        }
        let sample = &app.plots.series["Temperature"].points[0];
        assert_eq!(sample.xy, [1_794_565_335.123, 25.0]);
        assert_eq!(
            sample.measurement.as_ref().unwrap().completed_at_unix_ms,
            1_794_565_335_123
        );
        sender.disconnect().unwrap();
        pump_app(&ctx, &mut app, |c| c.phase() == Phase::Stopped);
        server.join().unwrap();
    }

    #[test]
    fn manual_points_keep_numeric_ticks_even_at_unix_sized_coordinates() {
        for start in [0.0, 1_794_565_335.0] {
            let ctx = egui::Context::default();
            let mut app = LabPlot::new(Vec::new());
            for offset in [0.0, 30.0, 60.0] {
                app.plots
                    .apply(PlotCommand::Point {
                        name: "Manual".into(),
                        time: start + offset,
                        value: 25.0,
                    })
                    .unwrap();
            }
            let labels = draw_labels(&ctx, [900.0, 600.0], |ui| app.update_ui(ui));
            let ticks: Vec<_> = labels.iter().filter(|t| t.pos.y > 570.0).collect();
            assert!(!ticks.is_empty());
            for tick in ticks {
                let text = &tick.galley.job.text;
                assert!(!text.contains(':'));
                assert!(text.chars().any(|c| c.is_ascii_digit()));
            }
        }
    }

    #[test]
    fn journal_tracks_acknowledged_state_while_hidden_and_preserves_it_on_reopen() {
        use lab_plot::integration::JOURNAL_CAPACITY;
        use lab_plot::tcp_client::Request;
        use serde_json::json;
        use test_support::*;

        let (gate_tx, gate_rx) = std::sync::mpsc::sync_channel(1);
        let (seen_tx, seen_rx) = std::sync::mpsc::sync_channel(1);
        let (address, server) = mock(move |mut socket| {
            hello(&mut socket);
            assert_eq!(
                read(&mut socket),
                json!({"id":2,"op":"subscribe","keys":["enabled","fault"]})
            );
            seen_tx.send(()).unwrap();
            gate_rx.recv_timeout(WAIT).unwrap();
            send(
                &mut socket,
                json!({"id":2,"status":"ok","keys":["enabled","fault"]}),
            );
            for key in ["enabled", "fault"] {
                send(
                    &mut socket,
                    json!({"event":"measurement","status":"ok","key":key,"value":true,"unit":"","completed_at_unix_ms":1000}),
                );
            }
            assert_eq!(read(&mut socket), json!({"id":3,"op":"ping"}));
            send(
                &mut socket,
                json!({"event":"measurement","status":"ok","key":"enabled","value":false,"unit":"","completed_at_unix_ms":2000}),
            );
            send(
                &mut socket,
                json!({"event":"measurement","status":"error","key":"fault","error":"read failed","completed_at_unix_ms":2000}),
            );
            send(&mut socket, json!({"id":3,"status":"ok"}));
            assert_eq!(
                read(&mut socket),
                json!({"id":4,"op":"unsubscribe","keys":["enabled"]})
            );
            seen_tx.send(()).unwrap();
            gate_rx.recv_timeout(WAIT).unwrap();
            send(&mut socket, json!({"id":4,"status":"ok","keys":["fault"]}));
            until_closed(&mut socket);
        });

        let ctx = egui::Context::default();
        let mut app = LabPlot::new(Vec::new());
        let sender = app.connection.sender();
        sender.connect(address).unwrap();
        pump_app(&ctx, &mut app, |c| c.phase() == Phase::Ready);
        sender
            .request(Request::Subscribe {
                keys: vec!["enabled".into(), "fault".into()],
            })
            .unwrap();
        seen_rx.recv_timeout(WAIT).unwrap();
        app.journal_visible = true;
        assert!(journal_text(&mut app).contains("No confirmed subscriptions"));
        gate_tx.send(()).unwrap();
        app.journal_visible = false;
        pump_app(&ctx, &mut app, |c| c.measurements().iter().len() == 2);
        let text = draw_text(&ctx, [900.0, 600.0], |ui| app.update_ui(ui));
        for hidden in ["enabled", "fault", "Boolean", "subscriptions"] {
            assert!(!text.contains(hidden), "unexpected {hidden}: {text}");
        }
        assert_eq!(app.connection.measurements().iter().len(), 2);
        app.journal_visible = true;
        let text = journal_text(&mut app);
        assert!(text.contains("Confirmed subscriptions\nenabled\nfault\nBoolean signals"));
        for expected in [
            "Connection 1: Ready",
            "Listening for measurements",
            "enabled: true",
            "fault: true",
            "1000 Unix ms",
            "Request 2",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
        assert!(text.contains(&measurement_time(1000).unwrap()));
        let history_len = app.connection.journal.len();
        let mut input = egui::RawInput::default();
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .events
            .push(egui::ViewportEvent::Close);
        ctx.run_ui(input, |ui| {
            journal_viewport_ui(ui, &app.connection, &app.plots, &mut app.journal_visible)
        })
        .drop_without_applying_deltas();
        assert!(!app.journal_visible);
        assert_eq!(app.connection.journal.len(), history_len);
        assert_eq!(app.connection.subscriptions.len(), 2);
        assert_eq!(app.connection.measurements().iter().len(), 2);
        assert_eq!(app.connection.phase(), Phase::Ready);
        assert!(!app.connection.is_closed());

        sender.request(Request::Ping).unwrap();
        pump_app(&ctx, &mut app, |c| {
            c.journal.iter().any(|e| e.request_id() == Some(3))
        });
        assert!(!app.journal_visible);
        assert!(matches!(
            app.connection
                .measurements()
                .get("enabled")
                .unwrap()
                .measurement
                .reading,
            Reading::Value {
                value: ScalarValue::Boolean(false),
                ..
            }
        ));
        assert_eq!(
            app.connection
                .measurements()
                .get("fault")
                .unwrap()
                .measurement
                .reading,
            Reading::Error("read failed".into())
        );
        let main = draw_text(&ctx, [900.0, 600.0], |ui| app.update_ui(ui));
        assert!(!main.contains("read failed"));
        assert!(
            app.connection
                .journal
                .iter()
                .any(|entry| entry.text().contains("fault at 2000: read failed"))
        );
        app.journal_visible = true;
        let text = journal_text(&mut app);
        for expected in [
            "enabled: false",
            "2000 Unix ms",
            "fault: read failed",
            "Request 2",
            "Request 3",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
        assert!(!text.contains("fault: true"));

        // Evict the subscribe response through the normal bounded journal path.
        app.journal_visible = false;
        for _ in 0..JOURNAL_CAPACITY {
            sender
                .plot(PlotCommand::Bind {
                    name: "missing".into(),
                    key: "unused".into(),
                })
                .unwrap();
        }
        pump_app(&ctx, &mut app, |c| c.evicted > 0);
        assert_eq!(app.connection.journal.len(), JOURNAL_CAPACITY);
        assert!(
            app.connection
                .journal
                .iter()
                .all(|e| e.request_id() != Some(2))
        );
        app.journal_visible = true;
        let text = journal_text(&mut app);
        assert!(text.contains("Confirmed subscriptions\nenabled\nfault\nBoolean signals"));
        assert!(text.contains("enabled: false"));
        assert!(text.contains("fault: read failed"));
        assert!(text.contains(&format!("{} older entries evicted", app.connection.evicted)));

        sender
            .request(Request::Unsubscribe {
                keys: vec!["enabled".into()],
            })
            .unwrap();
        seen_rx.recv_timeout(WAIT).unwrap();
        assert!(journal_text(&mut app).contains("enabled: false"));
        gate_tx.send(()).unwrap();
        app.journal_visible = false;
        pump_app(&ctx, &mut app, |c| !c.subscriptions.contains("enabled"));
        app.journal_visible = true;
        let text = journal_text(&mut app);
        assert!(text.contains("Confirmed subscriptions\nfault\nBoolean signals"));
        assert!(text.contains("No current Boolean observations"));
        assert!(text.contains("fault: read failed"));
        assert_eq!(
            app.connection
                .subscriptions
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["fault"]
        );

        app.journal_visible = false;
        sender.disconnect().unwrap();
        pump_app(&ctx, &mut app, |c| c.phase() == Phase::Stopped);
        assert!(app.connection.subscriptions.is_empty());
        assert_eq!(app.connection.measurements().iter().len(), 0);
        app.journal_visible = true;
        let text = journal_text(&mut app);
        for expected in [
            "Connection 1: Stopped",
            "No confirmed subscriptions",
            "No current Boolean observations",
            "Measurement stream: Stopped",
            "No read errors",
            "Reason: Shutdown",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
        assert!(!app.connection.is_closed());
        server.join().unwrap();
    }

    #[test]
    fn logic_only_keeps_intake_running_with_hidden_windows_and_busy_steel() {
        use crate::test_support::*;
        use eframe::App as _;
        use lab_plot::integration::JournalResult;
        use serde_json::json;
        use std::{
            sync::{Arc, mpsc},
            time::Instant,
        };

        const KEYS: [&str; 10] = [
            "furnace1/heater_temperature",
            "furnace1/sample_temperature",
            "furnace1/room_temperature",
            "furnace1/power",
            "processing/smooth/value",
            "processing/loop/setpoint",
            "processing/loop/output",
            "processing/loop/p",
            "processing/loop/i",
            "processing/loop/d",
        ];
        const BATCHES: u64 = 6;
        const SAMPLES: u64 = 20;

        let (consumed, next_batch) = mpsc::sync_channel(1);
        let (address, server) = mock(move |mut reader| {
            reader
                .get_mut()
                .set_read_timeout(Some(Duration::from_secs(20)))
                .unwrap();
            hello(&mut reader);
            assert_eq!(
                read(&mut reader),
                json!({"id":2,"op":"subscribe","keys":KEYS})
            );
            send(&mut reader, json!({"id":2,"status":"ok","keys":KEYS}));
            assert_eq!(
                read(&mut reader),
                json!({"id":3,"op":"get","key":"furnace1/power"})
            );
            for batch in 0..BATCHES {
                for sample in batch * SAMPLES + 1..=(batch + 1) * SAMPLES {
                    for key in KEYS {
                        send(
                            &mut reader,
                            json!({"event":"measurement","status":"ok","key":key,
                                   "value":sample,"unit":"degC","completed_at_unix_ms":sample}),
                        );
                    }
                }
                next_batch.recv_timeout(WAIT).unwrap();
            }
            send(
                &mut reader,
                json!({"id":3,"status":"ok","key":"furnace1/power","value":37,
                       "unit":"%","completed_at_unix_ms":0}),
            );
            until_closed(&mut reader);
        });

        let dir = tempfile::tempdir().unwrap();
        let preload = dir.path().join("intake.scm");
        let keys = KEYS.map(|key| format!("\"{key}\"")).join(" ");
        std::fs::write(
            &preload,
            format!(
                r#"(require-builtin steel/time)
                (plot/add! "Heater" "degC")
                (plot/bind! "Heater" "{heater}")
                (let await-ready ((attempts 150))
                  (unless (equal? (lab/status) "Ready")
                    (when (= attempts 0) (error "not ready"))
                    (time/sleep-ms 10)
                    (await-ready (- attempts 1))))
                (lab/subscribe! '({keys}))
                (unless (= (lab/get "furnace1/power") 37) (error "wrong reply"))"#,
                heater = KEYS[0],
            ),
        )
        .unwrap();
        let mut app = LabPlot::new(vec![preload]);
        app.connection.sender().connect(address).unwrap();
        let ctx = egui::Context::default();
        let (repaint, wakeups) = mpsc::sync_channel(1);
        ctx.set_request_repaint_callback(move |info| {
            if info.viewport_id == egui::ViewportId::ROOT && info.delay == Duration::from_millis(50)
            {
                let _ = repaint.try_send(());
            }
        });
        let mut frame = eframe::Frame::_new_kittest();
        let mut input = egui::RawInput::default();
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .minimized = Some(true);
        let mut tick = |app: &mut LabPlot| ctx.run_logic(&input, |ctx| app.logic(ctx, &mut frame));
        let first = ctx.cumulative_pass_nr();
        tick(&mut app);
        // egui can already have an immediate repaint pending on the first tick.
        tick(&mut app);
        assert!(wakeups.try_recv().is_ok());

        let mut pump = |app: &mut LabPlot, done: &dyn Fn(&LabPlot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !done(app) {
                tick(app);
                assert!(Instant::now() < deadline, "logic-only progress timed out");
                std::thread::sleep(Duration::from_millis(1));
            }
        };

        for batch in 1..=BATCHES {
            let expected = batch * SAMPLES;
            pump(&mut app, &|app| {
                app.connection
                    .measurements()
                    .iter()
                    .filter(|(_, entry)| entry.measurement.completed_at_unix_ms == expected)
                    .count()
                    == KEYS.len()
            });
            assert!(app.repl.is_busy());
            assert_eq!(app.connection.phase(), Phase::Ready);
            let history = &app.plots.series["Heater"].points;
            assert_eq!(history.len(), expected as usize);
            let latest = app.connection.measurements().get(KEYS[0]).unwrap().clone();
            assert!(Arc::ptr_eq(
                &latest.measurement,
                history.back().unwrap().measurement.as_ref().unwrap()
            ));
            consumed.send(()).unwrap();
        }
        pump(&mut app, &|app| !app.repl.is_busy());
        assert!(!app.repl_visible && !app.journal_visible && !app.connection.controls.visible);
        assert!(app.connection.stream_error.is_none());
        assert_eq!(
            app.connection.measurements().get(KEYS[9]).unwrap().sequence,
            BATCHES * SAMPLES * KEYS.len() as u64
        );
        let replies: Vec<_> = app
            .connection
            .journal
            .iter()
            .filter(|entry| entry.request_id() == Some(3))
            .collect();
        assert!(
            matches!(replies.as_slice(), [entry] if matches!(entry.result, JournalResult::Response(_)))
        );
        assert_eq!(ctx.cumulative_pass_nr(), first, "there was no UI pass");

        app.connection.begin_close();
        pump(&mut app, &|app| app.connection.is_closed());
        assert_eq!(app.connection.measurements().iter().len(), 0);
        assert_eq!(
            app.plots.series["Heater"].points.len(),
            (BATCHES * SAMPLES) as usize
        );
        server.join().unwrap();
    }

    #[test]
    fn logic_only_defers_window_close_until_client_has_finished() {
        use eframe::App as _;
        use egui::{ViewportCommand, ViewportId};

        let (seen_tx, seen_rx) = std::sync::mpsc::sync_channel(1);
        let (address, server) = test_support::mock(move |mut socket| {
            test_support::hello(&mut socket);
            seen_tx.send(()).unwrap();
            test_support::until_closed(&mut socket);
        });
        let ctx = egui::Context::default();
        let mut app = LabPlot::new(Vec::new());
        app.connection.sender().connect(address).unwrap();
        let mut frame = eframe::Frame::_new_kittest();
        let mut tick = |input| ctx.run_logic(input, |ctx| app.logic(ctx, &mut frame));
        let mut input = egui::RawInput::default();
        input
            .viewports
            .get_mut(&ViewportId::ROOT)
            .unwrap()
            .minimized = Some(true);
        tick(&input);
        seen_rx.recv_timeout(test_support::WAIT).unwrap();
        let mut close_input = input.clone();
        close_input
            .viewports
            .get_mut(&ViewportId::ROOT)
            .unwrap()
            .events
            .push(egui::ViewportEvent::Close);
        let output = tick(&close_input);
        assert!(
            output.viewport_commands[&ViewportId::ROOT].contains(&ViewportCommand::CancelClose)
        );
        let deadline = std::time::Instant::now() + test_support::WAIT;
        loop {
            let output = tick(&input);
            let commands = &output.viewport_commands[&ViewportId::ROOT];
            if commands.contains(&ViewportCommand::Close) {
                assert!(!commands.contains(&ViewportCommand::CancelClose));
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(app.connection.is_closed());
        server.join().unwrap();
    }

    #[test]
    fn journal_displays_curve_diagnostics_without_messages() {
        let ctx = egui::Context::default();
        let mut connection = Integration::default();
        let mut plots = PlotState::default();
        plots
            .apply(PlotCommand::Add {
                name: "temperature".into(),
                unit: "K".into(),
            })
            .unwrap();
        plots.series.get_mut("temperature").unwrap().error = Some("unit mismatch".into());
        connection.reason = Some("connection details".into());
        connection.subscriptions.insert("enabled".into());
        let draw = |connection: &Integration| {
            draw_text(&ctx, [900.0, 1100.0], |ui| {
                journal_viewport_ui(ui, connection, &plots, &mut true);
            })
        };
        let text = draw(&connection);
        for expected in [
            "Current State",
            "Messages",
            "Confirmed subscriptions",
            "Boolean signals",
            "No current Boolean observations",
            "No read errors",
            "Reason: connection details",
            "Curve temperature: unit mismatch",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
        assert!(connection.journal.is_empty());
        connection.stream_error = Some("observation_data_lost".into());
        let text = draw(&connection);
        assert!(text.contains("Stream stopped: observation_data_lost"));
        assert!(text.contains("Measurement continuity is not guaranteed"));
    }

    fn control_button(ctx: &egui::Context, app: &mut LabPlot, label: &str) {
        let size = [960.0, 820.0];
        let labels = draw_labels(ctx, size, |ui| app.update_ui(ui));
        let button = labels
            .iter()
            .find(|shape| shape.galley.job.text == label)
            .unwrap_or_else(|| {
                panic!(
                    "missing button {label}; labels: {:?}",
                    labels
                        .iter()
                        .map(|s| &s.galley.job.text)
                        .collect::<Vec<_>>()
                )
            });
        let pos = label_rect(button).center();
        for pressed in [true, false] {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size.into())),
                    events: vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                },
                |ui| app.update_ui(ui),
            )
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn control_clicks_use_one_tcp_session_and_gui_keeps_draining_measurements() {
        use crate::test_support::*;
        use lab_plot::tcp_client::Request;
        use serde_json::json;
        use std::{sync::mpsc, time::Instant};

        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("controls.scm");
        std::fs::write(
            &file,
            r#"
            (plot/add! "Curve" "V")
            (plot/bind! "Curve" "signal")
            (ui/panel-add! "p" "TCP controls")
            (ui/readout-add! "p" "state" "Status" "Idle")
            (ui/button-add! "p" "request" "Send test command"
              (lambda ()
                (ui/set-value! "p" "state" "Waiting for server")
                (lab/set! "actuator" 25)))
            (ui/show!)
        "#,
        )
        .unwrap();
        let mut app = LabPlot::new(vec![file]);
        let ctx = egui::Context::default();
        let pump = |app: &mut LabPlot, done: &dyn Fn(&LabPlot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(25);
            while !done(app) {
                draw_text(&ctx, [960.0, 820.0], |ui| app.update_ui(ui));
                assert!(Instant::now() < deadline, "control frame timeout");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        pump(&mut app, &|app| {
            app.connection.controls.visible && !app.repl.is_busy()
        });

        let (ack, wait) = mpsc::sync_channel(0);
        let (addr, server) = mock(move |mut reader| {
            hello(&mut reader);
            assert_eq!(
                read(&mut reader),
                json!({"id":2,"op":"subscribe","keys":["signal"]})
            );
            send(&mut reader, json!({"id":2,"status":"ok","keys":["signal"]}));
            for id in 3..=5 {
                assert_eq!(
                    read(&mut reader),
                    json!({"id":id,"op":"set","key":"actuator","value":25})
                );
                match id {
                    3 => {
                        send(
                            &mut reader,
                            json!({"event":"measurement","status":"ok","key":"signal","value":10.0,"unit":"V","completed_at_unix_ms":1234}),
                        );
                        wait.recv_timeout(WAIT).unwrap();
                        send(&mut reader, json!({"id":3,"status":"ok"}));
                    }
                    4 => send(
                        &mut reader,
                        json!({"id":4,"status":"error","error":"server rejected test command"}),
                    ),
                    _ => {
                        // Lose the reply while retaining the read side to detect retries.
                        reader
                            .get_mut()
                            .shutdown(std::net::Shutdown::Write)
                            .unwrap();
                        until_closed(&mut reader);
                    }
                }
            }
        });
        let sender = app.connection.sender();
        sender.connect(addr).unwrap();
        pump(&mut app, &|app| app.connection.phase() == Phase::Ready);
        sender
            .request(Request::Subscribe {
                keys: vec!["signal".into()],
            })
            .unwrap();
        pump(&mut app, &|app| {
            app.connection.subscriptions.contains("signal")
        });

        let button = "Send test command";
        control_button(&ctx, &mut app, button);
        assert!(app.repl.is_busy());
        pump(&mut app, &|app| {
            !app.plots.series["Curve"].points.is_empty()
        });
        assert!(app.repl.is_busy());
        let text = draw_text(&ctx, [960.0, 820.0], |ui| app.update_ui(ui));
        assert!(text.contains("Steel busy") && text.contains("Waiting for server"));
        control_button(&ctx, &mut app, button); // busy click is discarded
        ack.send(()).unwrap();
        pump(&mut app, &|app| !app.repl.is_busy());
        assert_eq!(
            app.connection.controls.panels[0].controls[1].feedback,
            Some(Ok("#true".into()))
        );
        draw_text(&ctx, [960.0, 820.0], |ui| app.update_ui(ui));
        assert_eq!(
            app.connection
                .journal
                .iter()
                .filter(|entry| entry.request_id() == Some(3))
                .count(),
            1
        );
        assert!(
            !app.connection
                .journal
                .iter()
                .any(|entry| entry.request_id() == Some(4))
        );

        control_button(&ctx, &mut app, button);
        pump(&mut app, &|app| !app.repl.is_busy());
        let text = draw_text(&ctx, [960.0, 820.0], |ui| app.update_ui(ui));
        assert!(text.contains("server rejected test command") && text.contains("Steel ready"));

        control_button(&ctx, &mut app, button);
        pump(&mut app, &|app| {
            !app.repl.is_busy() && app.connection.phase() == Phase::Stopped
        });
        let text = draw_text(&ctx, [960.0, 820.0], |ui| app.update_ui(ui));
        assert!(text.contains("OutcomeUnknown"), "{text}");
        assert_eq!(app.connection.connection, 1);
        assert_eq!(
            app.connection
                .journal
                .iter()
                .filter(|entry| matches!(entry.request_id(), Some(3..=5)))
                .count(),
            3
        );
        assert!(!app.repl_visible);
        server.join().unwrap();
    }

    #[test]
    fn main_window_only_shows_controls_status_and_critical_stream_warnings() {
        use lab_plot::integration::{JournalEntry, JournalResult};
        let ctx = egui::Context::default();
        let mut app = LabPlot::new(Vec::new());
        app.connection
            .subscriptions
            .insert("subscription_only".into());
        app.connection.reason = Some("ordinary connection details".into());
        app.connection.journal.push_back(JournalEntry {
            connection: 1,
            received_at: std::time::SystemTime::now(),
            result: JournalResult::Message("history only".into()),
        });
        app.plots
            .apply(PlotCommand::Add {
                name: "curve".into(),
                unit: "K".into(),
            })
            .unwrap();
        app.plots.series.get_mut("curve").unwrap().error = Some("curve read error".into());
        for error in [
            None,
            Some("observation_data_lost"),
            Some("observation_stream_closed"),
            Some("EventQueueOverflow"),
        ] {
            app.connection.stream_error = error.map(str::to_owned);
            let text = draw_text(&ctx, [900.0, 600.0], |ui| app.update_ui(ui));
            for expected in ["REPL", "Journal", "Controls", "STOPPED"] {
                assert!(text.contains(expected), "missing {expected}: {text}");
            }
            for hidden in [
                "Subscriptions",
                "subscription_only",
                "Boolean",
                "curve read error",
                "ordinary connection details",
                "history only",
                "Server results and subscriptions",
            ] {
                assert!(!text.contains(hidden), "unexpected {hidden}: {text}");
            }
            if let Some(error) = error {
                assert!(text.contains(error));
                assert!(text.contains("Measurement continuity is not guaranteed"));
            } else {
                assert!(!text.contains("Stream stopped"));
            }
        }
    }

    #[test]
    fn journal_keeps_both_areas_visible_when_resized_with_many_subscriptions() {
        use lab_plot::integration::{JournalEntry, JournalResult};
        let ctx = egui::Context::default();
        apply_mirage_theme(&ctx);
        let mut connection = Integration::default();
        connection
            .subscriptions
            .extend((0..100).map(|i| format!("instrument/very/long/parameter/name/{i}")));
        connection.journal.push_back(JournalEntry {
            connection: 1,
            received_at: std::time::SystemTime::now(),
            result: JournalResult::Message("history remains visible".into()),
        });
        for size in [[760.0, 560.0], [400.0, 280.0], [1000.0, 800.0]] {
            let text = draw_text(&ctx, size, |ui| {
                journal_viewport_ui(ui, &connection, &PlotState::default(), &mut true);
            });
            for expected in [
                "Current State",
                "Messages",
                "Connection 0: Stopped",
                "history remains visible",
            ] {
                assert!(
                    text.contains(expected),
                    "size {size:?}, missing {expected}: {text}"
                );
            }
        }
    }

    #[test]
    fn headless_gui_draws_discontinuous_curves_and_handles_close() {
        use lab_plot::tcp_client::{Measurement, Reading, ScalarValue};
        let ctx = egui::Context::default();
        let mut app = LabPlot::new(Vec::new());
        app.plots
            .apply(PlotCommand::Add {
                name: "A".into(),
                unit: "degC".into(),
            })
            .unwrap();
        app.plots
            .apply(PlotCommand::Bind {
                name: "A".into(),
                key: "a".into(),
            })
            .unwrap();
        for time in 0..3 {
            app.plots.measurement(Measurement {
                key: "a".into(),
                completed_at_unix_ms: time * 1000,
                reading: if time == 1 {
                    Reading::Error("read failed".into())
                } else {
                    Reading::Value {
                        value: ScalarValue::Float(20.0),
                        unit: "degC".into(),
                    }
                },
            });
        }
        app.connection.stream_error = Some("observation_data_lost".into());
        ctx.run_ui(egui::RawInput::default(), |ui| app.update_ui(ui))
            .drop_without_applying_deltas();
        assert_eq!(app.plots.series["A"].segments(), vec![0..1, 1..2]);
        let mut input = egui::RawInput::default();
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .events
            .push(egui::ViewportEvent::Close);
        ctx.run_ui(input, |ui| app.update_ui(ui))
            .drop_without_applying_deltas();
        assert!(app.connection.is_closed());
    }

    #[test]
    fn add_point_and_clear_series() {
        let mut state = PlotState::default();

        state
            .apply(PlotCommand::Add {
                name: "sample".into(),
                unit: "degC".into(),
            })
            .unwrap();

        state
            .apply(PlotCommand::Point {
                name: "sample".into(),
                time: 1.0,
                value: 25.0,
            })
            .unwrap();

        assert_eq!(state.series["sample"].points.len(), 1);
        assert_eq!(state.series["sample"].unit, "degC");

        state
            .apply(PlotCommand::Clear {
                name: "sample".into(),
            })
            .unwrap();

        assert!(state.series["sample"].points.is_empty());
    }

    #[test]
    fn point_history_is_bounded() {
        let mut state = PlotState::default();

        for i in 0..MAX_POINTS + 5 {
            state
                .apply(PlotCommand::Point {
                    name: "sample".into(),
                    time: i as f64,
                    value: i as f64,
                })
                .unwrap();
        }

        let points = &state.series["sample"].points;

        assert_eq!(points.len(), MAX_POINTS);
        assert_eq!(points.front().unwrap().xy[0], 5.0);
    }
}
