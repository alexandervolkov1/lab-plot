//! Steel controls requests and curves; never executes per-measurement callbacks.
//!
//! Run `(lab/connect! "127.0.0.1:7240")` first. It acknowledges admission, not
//! connection success. In a later REPL submission check `(lab/status)` for
//! `"Ready"`, then configure and subscribe (no busy-wait loop is necessary):
//! ```scheme
//! (plot/add! "Heater" "degC")
//! (plot/add! "Sample" "degC")
//! (plot/bind! "Heater" "heater_temperature")
//! (plot/bind! "Sample" "sample_temperature")
//! (lab/subscribe! '("heater_temperature" "sample_temperature"))
//! (lab/get "heater_temperature")
//! (lab/set! "power" 20) ; Integer, unlike 20.0 (Float)
//! (lab/describe) ; Structured association lists of parameters and actions
//! (lab/invoke-action! "furnace1/apply")
//! ```
//! `lab/connect!` also accepts `tcp://127.0.0.1:7240`,
//! `ws://127.0.0.1:7241/application/v1` and `wss://example.org/application/v1`.
//! No arity or return-value change: `#t` means admission, `Ready` means hello passed.
//! Set `LAB_PLOT_WS_ORIGIN` and/or `LAB_PLOT_WS_HEADERS` before launching the app.
//! Headers are a JSON object, e.g. `{"Authorization":"Bearer <secret>"}`; obtain
//! real secrets through your launcher/secret manager, never Steel source or URLs.
//! These settings apply only to WS/WSS; the subprotocol is fixed automatically.
//! Plain `ws://` is restricted to loopback (127/8, ::1, or names resolving there).
//! Remote WebSocket servers require `wss://`, even without custom headers.
//! Redirects are not followed. WSS uses WebPKI roots and validates the server name.
//! Rust callers can add private trust anchors via `WebSocketOptions::trust_certificate`.
//! The Steel interface has no certificate-verification bypass or custom CA setting.
//!
//! Network commands wait on the Steel thread for confirmed results; GUI stays live.
//! get returns Integer/Float/Boolean or the empty list () for no_data. Read/server
//! errors raise Steel errors. set!/invoke-action! return #true only after ACK.
//! subscribe!/unsubscribe! return the confirmed full list of keys.
//! describe returns (("parameters" (record ...)) ("actions" (record ...))), where each
//! record is an association list with string keys, e.g. ("key" "furnace1/power").
//! Optional fields are (). Integer metadata and values never pass through f64.
//! connect!/disconnect! still return #true on command admission, not completion.
//! Observe lab/status for Ready/Stopped. No extra connection or automatic retry.
//! The delivery deadline is 2 * client request timeout + 5 s (35 s by default).
//! On expiry, set!, invoke-action!, and all component requests (including reads)
//! raise OutcomeUnknown. Other requests raise ResponseUnavailable.
//! The GUI retains the last 200 results/errors and counts evicted entries.
//! `outcome_unknown`/`OutcomeUnknown` must never be interpreted as non-execution.
//! `(lab/set! "enabled" #t)` / `#f` send Boolean without numeric conversion.
//!
//! `(plot/unbind! "Heater")` keeps history; `(plot/remove! "Heater")` removes
//! the curve. Neither changes subscriptions. Use
//! `(lab/unsubscribe! '("heater_temperature"))` to stop receiving that key.
//! ACKs update the full subscription set; events queued before ACK remain valid.
//! `(plot/point! "manual" 1.0 20.0)` and `(plot/clear! "manual")` retain their
//! manual plotting semantics. Plot controls return admission, with application
//! errors shown in the GUI. The 256-command control queue rejects overflow.
//! `plot/panes` reads the last GUI-applied descriptions in creation order, as
//! a list of association lists with `"id"` and `"title"` keys.
//!
//! Replace a connection using `(lab/disconnect!)`, wait for `"Stopped"`, then
//! call `lab/connect!` again. Bindings/history survive; subscriptions do not.
use crate::{
    integration::ControlSender,
    plots::{MAIN_PANE, PlotCommand, pane_id, pane_title, parse_color},
    tcp_client::{
        Endpoint, Number, Parameter, Reading, Request, ResponseData, ScalarType, ScalarValue,
    },
};
use steel::{
    SteelVal,
    steel_vm::{engine::Engine, register_fn::RegisterFn},
};

mod ui;
pub use ui::register_ui_functions;

fn name(value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err("Series name cannot be empty".into());
    }
    text_limit(value)
}
fn text_limit(value: &str) -> Result<(), String> {
    if value.len() > 16 * 1024 {
        Err("Argument exceeds 16 KiB".into())
    } else {
        Ok(())
    }
}
/// Preserve Integer, Float and Boolean without implicit conversions.
pub fn set_value(value: &SteelVal) -> Result<ScalarValue, String> {
    match value {
        SteelVal::IntV(value) => Ok(ScalarValue::Integer(*value as i64)),
        SteelVal::BigNum(value) => value
            .to_string()
            .parse::<i64>()
            .map(ScalarValue::Integer)
            .map_err(|_| "Integer outside i64 range".into()),
        SteelVal::NumV(value) if value.is_finite() => Ok(ScalarValue::Float(*value)),
        SteelVal::BoolV(value) => Ok(ScalarValue::Boolean(*value)),
        _ => Err(
            "Expected an i64 Integer, finite Float or Boolean; this value type is unsupported"
                .into(),
        ),
    }
}

// Steel 0.8.3 casts u64 to isize; preserve the full metadata range.
fn unsigned_integer(id: u64) -> SteelVal {
    match isize::try_from(id) {
        Ok(id) => SteelVal::IntV(id),
        Err(_) => SteelVal::BigNum(steel::gc::Gc::new(id.into())),
    }
}

fn list(values: impl IntoIterator<Item = SteelVal>) -> SteelVal {
    SteelVal::ListV(values.into_iter().collect())
}
fn absent() -> SteelVal {
    list([])
}
fn string(value: impl Into<String>) -> SteelVal {
    SteelVal::StringV(value.into().into())
}
fn record(values: impl IntoIterator<Item = (&'static str, SteelVal)>) -> SteelVal {
    list(
        values
            .into_iter()
            .map(|(key, value)| list([string(key), value])),
    )
}
/// Read a Steel exact integer without truncation or Float coercion.
pub fn exact_u64(value: SteelVal) -> Option<u64> {
    match value {
        SteelVal::IntV(number) => u64::try_from(number).ok(),
        SteelVal::BigNum(number) => number.to_string().parse().ok(),
        _ => None,
    }
}

/// Preserve the protocol scalar type, including signed integers outside the machine range.
pub fn scalar(value: ScalarValue) -> SteelVal {
    match value {
        ScalarValue::Integer(v) => match isize::try_from(v) {
            Ok(v) => SteelVal::IntV(v),
            Err(_) => SteelVal::BigNum(steel::gc::Gc::new(v.into())),
        },
        ScalarValue::Float(v) => SteelVal::NumV(v),
        ScalarValue::Boolean(v) => SteelVal::BoolV(v),
    }
}
fn bound(value: Option<Number>) -> SteelVal {
    value.map_or_else(absent, |v| {
        scalar(match v {
            Number::Integer(v) => ScalarValue::Integer(v),
            Number::Float(v) => ScalarValue::Float(v),
        })
    })
}
fn parameter(p: Parameter) -> SteelVal {
    record([
        ("key", string(p.key)),
        (
            "type",
            string(match p.value_type {
                ScalarType::Integer => "Integer",
                ScalarType::Float => "Float",
                ScalarType::Boolean => "Boolean",
            }),
        ),
        ("min", bound(p.min)),
        ("max", bound(p.max)),
        ("unit", string(p.unit)),
        ("writable", SteelVal::BoolV(p.writable)),
        (
            "poll_period_ns",
            p.poll_period_ns.map_or_else(absent, unsigned_integer),
        ),
    ])
}
fn response_value(data: ResponseData) -> Result<SteelVal, String> {
    Ok(match data {
        ResponseData::Components(value) | ResponseData::ServerStatus(value) => {
            return json_value(value);
        }
        ResponseData::Ack => SteelVal::BoolV(true),
        ResponseData::NoData { .. } => absent(),
        ResponseData::Measurement(m) => match m.reading {
            Reading::Value { value, .. } => scalar(value),
            Reading::Error(e) => {
                return Err(format!(
                    "Read error for {} at {}: {e}",
                    m.key, m.completed_at_unix_ms
                ));
            }
        },
        ResponseData::Error(e) => {
            return Err(format!(
                "Server error{}: {}",
                e.key.map(|k| format!(" for {k}")).unwrap_or_default(),
                e.error
            ));
        }
        ResponseData::Subscriptions(keys) => list(keys.into_iter().map(string)),
        ResponseData::Parameters(parameters) => record([
            ("parameters", list(parameters.into_iter().map(parameter))),
            ("actions", absent()),
        ]),
        ResponseData::Description {
            parameters,
            actions,
        } => record([
            ("parameters", list(parameters.into_iter().map(parameter))),
            (
                "actions",
                list(actions.into_iter().map(|a| {
                    record([
                        ("key", string(a.key)),
                        ("description", string(a.description)),
                    ])
                })),
            ),
        ]),
        ResponseData::Hello { .. } => return Err("Unexpected hello result".into()),
    })
}

pub fn register_plot_functions(engine: &mut Engine, sender: ControlSender) {
    let tx = sender.clone();
    engine.register_fn(
        "plot/add!",
        move |curve: String, unit: String| -> Result<bool, String> {
            name(&curve)?;
            text_limit(&unit)?;
            tx.plot(PlotCommand::Add { name: curve, unit })
        },
    );
    let tx = sender.clone();
    engine.register_fn(
        "plot/point!",
        move |curve: String, time: f64, value: f64| -> Result<bool, String> {
            name(&curve)?;
            if !time.is_finite() || !value.is_finite() {
                return Err("Time and value must be finite".into());
            }
            tx.plot(PlotCommand::Point {
                name: curve,
                time,
                value,
            })
        },
    );
    let tx = sender.clone();
    engine.register_fn(
        "plot/clear!",
        move |curve: String| -> Result<bool, String> {
            name(&curve)?;
            tx.plot(PlotCommand::Clear { name: curve })
        },
    );
    let tx = sender.clone();
    engine.register_fn(
        "plot/bind!",
        move |curve: String, key: String| -> Result<bool, String> {
            name(&curve)?;
            text_limit(&key)?;
            tx.plot(PlotCommand::Bind { name: curve, key })
        },
    );
    let tx = sender.clone();
    engine.register_fn(
        "plot/unbind!",
        move |curve: String| -> Result<bool, String> {
            name(&curve)?;
            tx.plot(PlotCommand::Unbind { name: curve })
        },
    );
    let tx = sender.clone();
    engine.register_fn(
        "plot/remove!",
        move |curve: String| -> Result<bool, String> {
            name(&curve)?;
            tx.plot(PlotCommand::Remove { name: curve })
        },
    );
    let tx = sender.clone();
    engine.register_fn(
        "plot/pane-add!",
        move |id: String, title: String| -> Result<bool, String> {
            pane_id(&id)?;
            pane_title(&title)?;
            text_limit(&id)?;
            text_limit(&title)?;
            tx.plot(PlotCommand::PaneAdd { id, title })
        },
    );
    let tx = sender.clone();
    engine.register_fn(
        "plot/pane-rename!",
        move |id: String, title: String| -> Result<bool, String> {
            pane_id(&id)?;
            pane_title(&title)?;
            text_limit(&id)?;
            text_limit(&title)?;
            tx.plot(PlotCommand::PaneRename { id, title })
        },
    );
    let tx = sender.clone();
    engine.register_fn(
        "plot/pane-remove!",
        move |id: String| -> Result<bool, String> {
            pane_id(&id)?;
            text_limit(&id)?;
            if id == MAIN_PANE {
                return Err("Cannot remove the main plot pane".into());
            }
            tx.plot(PlotCommand::PaneRemove { id })
        },
    );
    let tx = sender.clone();
    engine.register_fn(
        "plot/set-pane!",
        move |curve: String, id: String| -> Result<bool, String> {
            name(&curve)?;
            pane_id(&id)?;
            text_limit(&id)?;
            tx.plot(PlotCommand::SetPane { name: curve, id })
        },
    );
    let tx = sender.clone();
    engine.register_fn(
        "plot/set-color!",
        move |curve: String, color: String| -> Result<bool, String> {
            name(&curve)?;
            let color = parse_color(&color)?;
            tx.plot(PlotCommand::SetColor {
                name: curve,
                color: Some(color),
            })
        },
    );
    let tx = sender.clone();
    engine.register_fn(
        "plot/reset-color!",
        move |curve: String| -> Result<bool, String> {
            name(&curve)?;
            tx.plot(PlotCommand::SetColor {
                name: curve,
                color: None,
            })
        },
    );
    engine.register_fn("plot/panes", move || -> SteelVal {
        list(sender.panes().iter().map(|pane| {
            record([
                ("id", string(pane.id.as_str())),
                ("title", string(pane.title.as_str())),
            ])
        }))
    });
}

pub fn register_lab_functions(engine: &mut Engine, sender: ControlSender) {
    let tx = sender.clone();
    engine.register_fn(
        "lab/parameter-set!",
        move |name: String, parameter: String, value: SteelVal| -> Result<SteelVal, String> {
            text_limit(&name)?;
            text_limit(&parameter)?;
            let value = match &value {
                SteelVal::StringV(value) => {
                    text_limit(value)?;
                    serde_json::json!(value.as_str())
                }
                _ => match set_value(&value)? {
                    ScalarValue::Integer(v) => serde_json::json!(v),
                    ScalarValue::Float(v) => serde_json::json!(v),
                    ScalarValue::Boolean(v) => serde_json::json!(v),
                },
            };
            tx.request_wait(Request::Components {
                command: serde_json::json!({
                    "action": "parameter_set", "name": name,
                    "parameter": parameter, "value": value
                }),
            })
            .and_then(response_value)
        },
    );
    for (function, action) in [
        ("lab/component-create!", "create"),
        ("lab/component-configure!", "configure"),
    ] {
        let tx = sender.clone();
        engine.register_fn(
            function,
            move |configuration: String, revision: u64| -> Result<SteelVal, String> {
                text_limit(&configuration)?;
                let configuration: serde_json::Value =
                    serde_json::from_str(&configuration).map_err(|e| e.to_string())?;
                tx.request_wait(Request::Components {
                    command: serde_json::json!({
                        "action": action,
                        "configuration": configuration,
                        "expected_revision": revision
                    }),
                })
                .and_then(response_value)
            },
        );
    }
    let tx = sender.clone();
    engine.register_fn(
        "lab/component-delete!",
        move |name: String, cascade: bool, revision: u64| {
            tx.request_wait(Request::Components {
                command: serde_json::json!({
                    "action": "delete", "name": name, "cascade": cascade,
                    "expected_revision": revision
                }),
            })
            .and_then(response_value)
        },
    );
    let tx = sender.clone();
    engine.register_fn(
        "lab/controller-state!",
        move |name: String, state: String, revision: u64| {
            tx.request_wait(Request::Components {
                command: serde_json::json!({
                    "action": "state", "name": name, "state": state,
                    "expected_revision": revision
                }),
            })
            .and_then(response_value)
        },
    );
    let tx = sender.clone();
    engine.register_fn(
        "lab/controller-bind!",
        move |name: String, target: String, timeout: u64, revision: u64| {
            tx.request_wait(Request::Components {
                command: serde_json::json!({
                    "action": "bind", "name": name, "target": target,
                    "command_timeout_ms": timeout, "expected_revision": revision
                }),
            })
            .and_then(response_value)
        },
    );

    let tx = sender.clone();
    engine.register_fn("lab/components", move || {
        tx.request_wait(Request::Components {
            command: serde_json::json!({"action":"list"}),
        })
        .and_then(response_value)
    });
    let tx = sender.clone();
    engine.register_fn("lab/component-types", move || {
        tx.request_wait(Request::Components {
            command: serde_json::json!({"action":"types"}),
        })
        .and_then(response_value)
    });
    let tx = sender.clone();
    engine.register_fn("lab/outputs", move || {
        tx.request_wait(Request::Components {
            command: serde_json::json!({"action":"outputs"}),
        })
        .and_then(response_value)
    });
    let tx = sender.clone();
    engine.register_fn(
        "lab/component!",
        move |command: String| -> Result<SteelVal, String> {
            text_limit(&command)?;
            let command: serde_json::Value =
                serde_json::from_str(&command).map_err(|e| e.to_string())?;
            if !command.is_object() {
                return Err("Expected component command object".into());
            }
            tx.request_wait(Request::Components { command })
                .and_then(response_value)
        },
    );

    let tx = sender.clone();
    engine.register_fn(
        "lab/connect!",
        move |address: String| -> Result<bool, String> {
            let endpoint = address
                .parse::<Endpoint>()
                .and_then(Endpoint::with_environment)
                .map_err(|_| {
                    "Invalid endpoint or WebSocket environment configuration".to_string()
                })?;
            tx.connect_endpoint(endpoint)
        },
    );
    let tx = sender.clone();
    engine.register_fn("lab/disconnect!", move || tx.disconnect());
    let tx = sender.clone();
    engine.register_fn("lab/status", move || tx.status().name().to_owned());
    for (name, request) in [
        ("lab/ping", Request::Ping),
        ("lab/server-status", Request::ServerStatus),
        (
            "lab/save!",
            Request::Components {
                command: serde_json::json!({"action":"save"}),
            },
        ),
    ] {
        let tx = sender.clone();
        engine.register_fn(name, move || {
            tx.request_wait(request.clone()).and_then(response_value)
        });
    }
    let tx = sender.clone();
    engine.register_fn("lab/subscribe!", move |keys: Vec<String>| {
        tx.request_wait(Request::Subscribe { keys })
            .and_then(response_value)
    });
    let tx = sender.clone();
    engine.register_fn("lab/unsubscribe!", move |keys: Vec<String>| {
        tx.request_wait(Request::Unsubscribe { keys })
            .and_then(response_value)
    });
    let tx = sender.clone();
    engine.register_fn("lab/get", move |key: String| {
        tx.request_wait(Request::Get { key })
            .and_then(response_value)
    });
    let tx = sender.clone();
    engine.register_fn("lab/describe", move || {
        tx.request_wait(Request::Describe).and_then(response_value)
    });
    let tx = sender.clone();
    engine.register_fn("lab/invoke-action!", move |key: String| {
        tx.request_wait(Request::InvokeAction { key })
            .and_then(response_value)
    });
    engine.register_fn(
        "lab/set!",
        move |key: String, value: SteelVal| -> Result<SteelVal, String> {
            sender
                .request_wait(Request::Set {
                    key,
                    value: set_value(&value)?,
                })
                .and_then(response_value)
        },
    );
}

// Shared conversion for opaque component results and diagnostic snapshots.
fn json_value(value: serde_json::Value) -> Result<SteelVal, String> {
    Ok(match value {
        serde_json::Value::Null => absent(),
        serde_json::Value::Bool(v) => SteelVal::BoolV(v),
        serde_json::Value::String(v) => string(v),
        serde_json::Value::Number(v) => {
            if let Some(n) = v.as_i64() {
                scalar(ScalarValue::Integer(n))
            } else if let Some(n) = v.as_u64() {
                unsigned_integer(n)
            } else if !v.as_str().contains(['.', 'e', 'E']) {
                SteelVal::BigNum(steel::gc::Gc::new(
                    v.as_str().parse().map_err(|_| "Invalid JSON integer")?,
                ))
            } else {
                SteelVal::NumV(v.as_f64().ok_or("JSON number outside Steel Float range")?)
            }
        }
        serde_json::Value::Array(values) => list(
            values
                .into_iter()
                .map(json_value)
                .collect::<Result<Vec<_>, _>>()?,
        ),
        serde_json::Value::Object(values) => list(
            values
                .into_iter()
                .map(|(k, v)| Ok(list([string(k), json_value(v)?])))
                .collect::<Result<Vec<_>, String>>()?,
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unsigned_metadata_remains_exact_across_machine_integer_boundary() {
        for id in [1, i64::MAX as u64, i64::MAX as u64 + 1, u64::MAX] {
            assert_eq!(unsigned_integer(id).to_string(), id.to_string());
        }
    }
}
