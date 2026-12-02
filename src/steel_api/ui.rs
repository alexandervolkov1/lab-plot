use std::time::Duration;

use super::{exact_u64, list, parse_color, record, string, text_limit};
use crate::{
    control_panels::{
        ControlKind, ControlValue, IndicatorColors, MeasurementBinding, PanelCommand, ReadoutFormat,
    },
    integration::ControlSender,
    steel_callbacks::{install, panels, procedure_predicate, send},
};
use steel::{
    SteelVal,
    rvals::SteelString,
    steel_vm::{engine::Engine, register_fn::RegisterFn},
};

fn label(value: &SteelString, description: &str) -> Result<String, String> {
    let value = value.as_str();
    text_limit(value)?;
    if value.trim().is_empty() {
        return Err(format!("{description} cannot be empty"));
    }
    Ok(value.to_owned())
}

fn control_labels(
    panel: &SteelString,
    id: &SteelString,
    title: &SteelString,
) -> Result<(String, String, String), String> {
    Ok((
        label(panel, "Panel ID")?,
        label(id, "Control ID")?,
        label(title, "Control label")?,
    ))
}

fn number(value: &SteelVal) -> Result<f64, String> {
    match value {
        SteelVal::IntV(n) => Ok(*n as f64),
        SteelVal::NumV(n) => Ok(*n),
        SteelVal::BigNum(n) => n
            .to_string()
            .parse()
            .map_err(|_| "Expected a number".into()),
        _ => Err("Expected an Integer or Float".into()),
    }
}

fn boolean(value: SteelVal) -> Result<bool, String> {
    match value {
        SteelVal::BoolV(b) => Ok(b),
        _ => Err("Expected a Boolean".into()),
    }
}

pub fn register_ui_functions(engine: &mut Engine, sender: ControlSender) {
    let predicate = procedure_predicate(engine);

    let tx = sender.clone();
    engine.register_fn(
        "ui/panel-add!",
        move |panel: SteelString, title: SteelString| -> Result<bool, String> {
            let panel = label(&panel, "Panel ID")?;
            let title = label(&title, "Panel title")?;
            send(&tx, |_| Ok(PanelCommand::Add { panel, title }))
        },
    );

    let tx = sender.clone();
    engine.register_fn(
        "ui/panel-rename!",
        move |panel: SteelString, title: SteelString| -> Result<bool, String> {
            let panel = label(&panel, "Panel ID")?;
            let title = label(&title, "Panel title")?;
            send(&tx, |model| {
                model.panel(&panel)?;
                Ok(PanelCommand::Rename { panel, title })
            })
        },
    );

    let tx = sender.clone();
    engine.register_fn("ui/panel-remove!", move |panel: SteelString| {
        let panel = label(&panel, "Panel ID")?;
        send(&tx, |model| {
            model.panel(&panel)?;
            Ok(PanelCommand::Remove { panel })
        })
    });

    engine.register_fn("ui/panels", || {
        panels(|model| {
            list(model.panels.iter().map(|panel| {
                record([
                    ("id", string(panel.id.as_str())),
                    ("title", string(panel.title.as_str())),
                ])
            }))
        })
    });

    for (name, visible) in [("ui/show!", true), ("ui/hide!", false)] {
        let tx = sender.clone();
        engine.register_fn(name, move || send(&tx, |_| Ok(PanelCommand::Show(visible))));
    }

    let tx = sender.clone();
    engine.register_fn(
        "ui/button-add!",
        move |panel: SteelString,
              id: SteelString,
              title: SteelString,
              callback: SteelVal|
              -> Result<bool, String> {
            let (panel, id, title) = control_labels(&panel, &id, &title)?;
            install(
                &tx,
                panel,
                id,
                title,
                ControlKind::Button,
                Some((predicate, callback)),
            )
        },
    );

    let tx = sender.clone();
    engine.register_fn(
        "ui/number-add!",
        move |panel: SteelString,
              id: SteelString,
              title: SteelString,
              initial: SteelVal,
              min: SteelVal,
              max: SteelVal,
              step: SteelVal,
              callback: SteelVal|
              -> Result<bool, String> {
            let (panel, id, title) = control_labels(&panel, &id, &title)?;
            let kind = ControlKind::number(
                number(&initial)?,
                number(&min)?,
                number(&max)?,
                number(&step)?,
            )?;
            install(&tx, panel, id, title, kind, Some((predicate, callback)))
        },
    );

    let tx = sender.clone();
    engine.register_fn(
        "ui/toggle-add!",
        move |panel: SteelString,
              id: SteelString,
              title: SteelString,
              initial: SteelVal,
              callback: SteelVal|
              -> Result<bool, String> {
            let (panel, id, title) = control_labels(&panel, &id, &title)?;
            let kind = ControlKind::Toggle(boolean(initial)?);
            install(&tx, panel, id, title, kind, Some((predicate, callback)))
        },
    );

    let tx = sender.clone();
    engine.register_fn(
        "ui/readout-add!",
        move |panel: SteelString,
              id: SteelString,
              title: SteelString,
              initial: SteelString|
              -> Result<bool, String> {
            let (panel, id, title) = control_labels(&panel, &id, &title)?;
            text_limit(&initial)?;
            install(
                &tx,
                panel,
                id,
                title,
                ControlKind::Readout(initial.as_str().to_owned()),
                None,
            )
        },
    );

    let tx = sender.clone();
    engine.register_fn(
        "ui/control-remove!",
        move |panel: SteelString, control: SteelString| {
            let panel = label(&panel, "Panel ID")?;
            let control = label(&control, "Control ID")?;
            send(&tx, |model| {
                model.control(&panel, &control)?;
                Ok(PanelCommand::RemoveControl { panel, control })
            })
        },
    );

    let tx = sender.clone();
    engine.register_fn(
        "ui/set-value!",
        move |panel: SteelString, control: SteelString, input: SteelVal| -> Result<bool, String> {
            let panel = label(&panel, "Panel ID")?;
            let control = label(&control, "Control ID")?;
            let value = match input {
                SteelVal::BoolV(b) => ControlValue::Boolean(b),
                SteelVal::StringV(value) => {
                    text_limit(value.as_str())?;
                    ControlValue::Text(value.as_str().into())
                }
                _ => ControlValue::Number(number(&input)?),
            };
            send(&tx, |model| {
                let item = model.control(&panel, &control)?;
                item.kind.validate_value(&value)?;
                let revision = item
                    .explicit_revision
                    .checked_add(1)
                    .ok_or("Control revisions exhausted")?;
                Ok(PanelCommand::SetValue {
                    panel,
                    control,
                    value,
                    revision,
                })
            })
        },
    );

    register_live_controls(engine, &sender);

    engine.register_fn(
        "ui/set-enabled!",
        move |panel: SteelString, control: SteelString, input: SteelVal| -> Result<bool, String> {
            let panel = label(&panel, "Panel ID")?;
            let control = label(&control, "Control ID")?;
            let enabled = boolean(input)?;
            send(&sender, |model| {
                model.control(&panel, &control)?;
                Ok(PanelCommand::SetEnabled {
                    panel,
                    control,
                    enabled,
                })
            })
        },
    );
}

fn register_live_controls(engine: &mut Engine, sender: &ControlSender) {
    let tx = sender.clone();
    engine.register_fn(
        "ui/indicator-add!",
        move |panel: SteelString, id: SteelString, title: SteelString, initial: SteelVal| {
            let (panel, id, title) = control_labels(&panel, &id, &title)?;
            let kind = ControlKind::Indicator {
                value: boolean(initial)?,
                colors: IndicatorColors::default(),
            };
            install(&tx, panel, id, title, kind, None)
        },
    );

    let tx = sender.clone();
    engine.register_fn(
        "ui/bind!",
        move |panel: SteelString, id: SteelString, key: SteelString, max_age: SteelVal| {
            text_limit(&key)?;
            if key.is_empty() {
                return Err("Signal key cannot be empty".into());
            }
            let max_age = exact_u64(max_age)
                .filter(|&age| age > 0)
                .ok_or("max-age-ms must be a positive integer in the u64 range")?;
            set_binding(
                &tx,
                &panel,
                &id,
                Some(MeasurementBinding {
                    key: key.as_str().into(),
                    max_age: Duration::from_millis(max_age),
                }),
            )
        },
    );

    let tx = sender.clone();
    engine.register_fn("ui/unbind!", move |panel: SteelString, id: SteelString| {
        set_binding(&tx, &panel, &id, None)
    });

    let tx = sender.clone();
    engine.register_fn(
        "ui/set-format!",
        move |panel: SteelString, id: SteelString, format: SteelString, precision: SteelVal| {
            let panel = label(&panel, "Panel ID")?;
            let control = label(&id, "Control ID")?;
            let precision = exact_u64(precision)
                .filter(|&n| n <= 15)
                .ok_or("Precision must be an integer from 0 to 15")?
                as usize;
            let format = match format.as_str() {
                "auto" => ReadoutFormat::Auto,
                "fixed" => ReadoutFormat::Fixed(precision),
                "scientific" => ReadoutFormat::Scientific(precision),
                "engineering" => ReadoutFormat::Engineering(precision),
                _ => return Err("Expected auto, fixed, scientific or engineering".into()),
            };
            send(&tx, |model| {
                if !matches!(
                    model.control(&panel, &control)?.kind,
                    ControlKind::Readout(_)
                ) {
                    return Err("Only Readout supports numeric formatting".into());
                }
                Ok(PanelCommand::SetFormat {
                    panel,
                    control,
                    format,
                })
            })
        },
    );

    let tx = sender.clone();
    engine.register_fn(
        "ui/set-indicator-colors!",
        move |panel: SteelString,
              id: SteelString,
              when_true: SteelString,
              when_false: SteelString| {
            let panel = label(&panel, "Panel ID")?;
            let control = label(&id, "Control ID")?;
            let colors = IndicatorColors {
                when_true: parse_color(&when_true)?,
                when_false: parse_color(&when_false)?,
            };
            send(&tx, |model| {
                if !matches!(
                    model.control(&panel, &control)?.kind,
                    ControlKind::Indicator { .. }
                ) {
                    return Err("Only Indicator supports lamp colors".into());
                }
                Ok(PanelCommand::SetIndicatorColors {
                    panel,
                    control,
                    colors,
                })
            })
        },
    );
}

fn set_binding(
    sender: &ControlSender,
    panel: &SteelString,
    id: &SteelString,
    binding: Option<MeasurementBinding>,
) -> Result<bool, String> {
    let panel = label(panel, "Panel ID")?;
    let control = label(id, "Control ID")?;
    send(sender, |model| {
        if !matches!(
            model.control(&panel, &control)?.kind,
            ControlKind::Readout(_) | ControlKind::Indicator { .. }
        ) {
            return Err("Only Readout and Indicator support measurement bindings".into());
        }
        Ok(PanelCommand::SetBinding {
            panel,
            control,
            binding,
        })
    })
}
