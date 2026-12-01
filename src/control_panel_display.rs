use eframe::egui;
use lab_plot::control_panels::{CallbackArgs, CallbackId, Control, ControlKind, ControlPanels};

pub(crate) const VIEWPORT: &str = "lab_plot_controls";
type ControlInvocation = (CallbackId, CallbackArgs);

pub(crate) fn show(
    ctx: &egui::Context,
    model: &mut ControlPanels,
    busy: bool,
) -> Option<ControlInvocation> {
    if !model.visible {
        return None;
    }
    ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of(VIEWPORT),
        egui::ViewportBuilder::default()
            .with_title("Controls")
            .with_inner_size([520.0, 620.0])
            .with_min_inner_size([300.0, 240.0]),
        |ui, class| {
            if class == egui::ViewportClass::EmbeddedWindow {
                return contents(ui, model, busy);
            }
            if ui.input(|input| input.viewport().close_requested()) {
                model.visible = false;
                return None;
            }
            egui::CentralPanel::default()
                .show(ui, |ui| contents(ui, model, busy))
                .inner
        },
    )
}

fn contents(ui: &mut egui::Ui, model: &mut ControlPanels, busy: bool) -> Option<ControlInvocation> {
    ui.label(if busy { "Steel busy" } else { "Steel ready" });
    if let Some(error) = &model.detached_error {
        ui.colored_label(ui.visuals().error_fg_color, error);
    }
    if model.panels.is_empty() {
        ui.label("No control panels registered");
    }
    let mut invocation = None;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for panel in &mut model.panels {
                ui.push_id(&panel.id, |ui| {
                    ui.group(|ui| {
                        ui.set_width(ui.available_width());
                        ui.heading(&panel.title);
                        for control in &mut panel.controls {
                            let enabled = !busy && invocation.is_none() && control.enabled;
                            let salt = egui::IdSalt::new((&control.id, control.callback));
                            let action = ui
                                .push_id(salt, |ui| show_control(ui, control, enabled))
                                .inner;
                            if let Some(args) = action
                                && let Some(id) = control.callback
                            {
                                invocation = Some((id, args));
                            }
                        }
                    });
                });
            }
        });
    invocation
}

fn show_control(ui: &mut egui::Ui, item: &mut Control, enabled: bool) -> Option<CallbackArgs> {
    let action = ui
        .horizontal_wrapped(|ui| match &mut item.kind {
            ControlKind::Button => ui
                .add_enabled(enabled, egui::Button::new(&item.label))
                .clicked()
                .then_some(CallbackArgs::None),
            ControlKind::Toggle(value) => {
                let mut proposed = *value;
                ui.add_enabled(enabled, egui::Checkbox::new(&mut proposed, &item.label))
                    .changed()
                    .then_some(CallbackArgs::Boolean(proposed))
            }
            ControlKind::Number {
                value,
                draft,
                min,
                max,
                step,
            } => {
                ui.label(&item.label);
                ui.add_enabled(
                    enabled,
                    egui::DragValue::new(draft)
                        .range(*min..=*max)
                        .speed(*step)
                        .update_while_editing(false),
                );
                // Enter commits DragValue's editor. Apply submits the draft to Steel.
                ui.add_enabled(enabled && *draft != *value, egui::Button::new("Apply"))
                    .clicked()
                    .then_some(CallbackArgs::Number(*draft))
            }
            ControlKind::Readout(value) => {
                ui.label(&item.label);
                ui.strong(value.as_str());
                None
            }
        })
        .inner;
    if let Some(feedback) = &item.feedback {
        match feedback {
            Ok(text) => {
                ui.label(format!("Last callback · {text}"));
            }
            Err(error) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        }
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use lab_plot::{
        integration::Integration, plots::PlotState, steel_api::register_ui_functions,
        steel_callbacks::SteelCallbacks,
    };
    use steel::{SteelVal, steel_vm::engine::Engine};

    fn definitions(engine: &mut Engine, source: String) -> ControlPanels {
        let mut bridge = Integration::default();
        register_ui_functions(engine, bridge.sender());
        engine.compile_and_run_raw_program(source).unwrap();
        bridge.update(&mut PlotState::default());
        std::mem::take(&mut bridge.controls)
    }

    fn input(events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(520.0, 360.0),
            )),
            events,
            ..Default::default()
        }
    }

    fn hit(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    fn draw(
        ctx: &egui::Context,
        model: &mut ControlPanels,
        busy: bool,
        events: Vec<egui::Event>,
    ) -> (Vec<(String, egui::Pos2)>, Option<ControlInvocation>) {
        let mut action = None;
        let output = ctx.run_ui(input(events), |ui| {
            egui::CentralPanel::default().show(ui, |ui| action = contents(ui, model, busy));
        });
        fn labels(shape: &egui::Shape, clip: egui::Rect, out: &mut Vec<(String, egui::Pos2)>) {
            match shape {
                egui::Shape::Vec(children) => children.iter().for_each(|s| labels(s, clip, out)),
                egui::Shape::Text(text) => {
                    let center = text.pos + text.galley.size() * 0.5;
                    if clip.contains(center) {
                        out.push((text.galley.job.text.clone(), center));
                    }
                }
                _ => {}
            }
        }
        let mut text = vec![];
        for shape in &output.shapes {
            labels(&shape.shape, shape.clip_rect, &mut text);
        }
        output.drop_without_applying_deltas();
        (text, action)
    }

    #[test]
    fn scroll_reaches_last_panel_and_number_invokes_only_on_apply() {
        let ctx = egui::Context::default();
        let mut engine = Engine::new();
        let _registry = SteelCallbacks::new(&mut engine);
        let mut source = String::new();
        for n in 0..24 {
            source.push_str(&format!(r#"(ui/panel-add! "p{n}" "Panel {n}")"#));
        }
        source.push_str(r#"(ui/number-add! "p23" "edit" "Temperature" 2 0 10 1 (lambda (x) x))"#);
        let mut model = definitions(&mut engine, source);
        let ending = model.panels.last_mut().unwrap();
        let number = &mut ending.controls[0];
        let id = number.callback.unwrap();
        if let ControlKind::Number { draft, .. } = &mut number.kind {
            *draft = 5.0;
        }
        draw(&ctx, &mut model, false, vec![]);
        let (labels, action) = draw(&ctx, &mut model, false, vec![]);
        assert!(action.is_none());
        assert!(labels.iter().any(|(label, _)| label == "Panel 0"));
        assert!(!labels.iter().any(|(label, _)| label == "Panel 23"));

        draw(
            &ctx,
            &mut model,
            false,
            vec![
                egui::Event::PointerMoved(egui::pos2(200.0, 150.0)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -1800.0),
                    modifiers: egui::Modifiers::NONE,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                },
            ],
        );
        for _ in 0..20 {
            draw(&ctx, &mut model, false, vec![]);
        }
        let (labels, action) = draw(&ctx, &mut model, false, vec![]);
        assert!(action.is_none());
        assert!(labels.iter().any(|(label, _)| label == "Panel 23"));
        let apply = labels.iter().find(|(label, _)| label == "Apply").unwrap().1;
        draw(&ctx, &mut model, true, hit(apply, true));
        assert!(draw(&ctx, &mut model, true, hit(apply, false)).1.is_none());
        draw(&ctx, &mut model, false, vec![]);
        assert!(draw(&ctx, &mut model, false, hit(apply, true)).1.is_none());
        assert_eq!(
            draw(&ctx, &mut model, false, hit(apply, false)).1,
            Some((id, CallbackArgs::Number(5.0)))
        );
        assert!(matches!(
            model.panels[23].controls[0].kind,
            ControlKind::Number { value: 2.0, .. }
        ));
    }

    #[test]
    fn native_viewport_close_preserves_the_control_and_its_closure() {
        // Keep the mock immediate viewport renderer scoped to its own thread.
        std::thread::spawn(|| {
            use std::{cell::Cell, rc::Rc};

            let ctx = egui::Context::default();
            ctx.set_embed_viewports(false);
            let close = Rc::new(Cell::new(false));
            let close_requested = close.clone();
            egui::Context::set_immediate_viewport_renderer(move |ctx, mut viewport| {
                assert_eq!(viewport.ids.this, egui::ViewportId::from_hash_of(VIEWPORT));
                let mut raw = input(vec![]);
                raw.viewport_id = viewport.ids.this;
                let info = raw.viewports.entry(viewport.ids.this).or_default();
                info.parent = Some(viewport.ids.parent);
                if close_requested.get() {
                    info.events.push(egui::ViewportEvent::Close);
                }
                ctx.run_ui(raw, &mut viewport.viewport_ui_cb)
                    .drop_without_applying_deltas();
            });

            let mut engine = Engine::new();
            let registry = SteelCallbacks::new(&mut engine);
            let mut model = definitions(
                &mut engine,
                r#"
                (ui/panel-add! "p" "Panel")
                (let ((n 0))
                  (ui/button-add! "p" "next" "Next"
                    (lambda () (set! n (+ n 1)) n)))
                (ui/show!)
            "#
                .into(),
            );
            let id = model.panels[0].controls[0].callback.unwrap();
            assert_eq!(
                registry
                    .invoke(&mut engine, id, CallbackArgs::None)
                    .unwrap()
                    .0,
                SteelVal::IntV(1)
            );
            close.set(true);
            ctx.run_ui(input(vec![]), |ui| {
                show(ui.ctx(), &mut model, false);
            })
            .drop_without_applying_deltas();
            assert!(!model.visible);
            close.set(false);
            model.visible = true;
            ctx.run_ui(input(vec![]), |ui| {
                show(ui.ctx(), &mut model, false);
            })
            .drop_without_applying_deltas();
            assert!(model.visible);
            assert_eq!(model.panels[0].controls[0].callback, Some(id));
            assert_eq!(
                registry
                    .invoke(&mut engine, id, CallbackArgs::None)
                    .unwrap()
                    .0,
                SteelVal::IntV(2)
            );
        })
        .join()
        .unwrap();
    }
}
