//! Strict protocol-v1 envelope and typed field decoding.
use super::{MAX_RESPONSE_FRAME_BYTES, Number, ScalarValue};
use serde::de::{Deserialize, DeserializeOwned, Deserializer, Error, MapAccess, Visitor};
use serde_json::value::RawValue;
use std::{collections::BTreeMap, fmt};

#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    Value { value: ScalarValue, unit: String },
    Error(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Measurement {
    pub key: String,
    pub completed_at_unix_ms: u64,
    pub reading: Reading,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarType {
    Integer,
    Float,
    Boolean,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Parameter {
    pub key: String,
    pub value_type: ScalarType,
    /// Boolean bounds are explicitly null; numeric bounds retain their type.
    pub min: Option<Number>,
    pub max: Option<Number>,
    pub unit: String,
    pub writable: bool,
    pub poll_period_ns: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionDescription {
    pub key: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerError {
    pub error: String,
    pub key: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResponseData {
    Components(serde_json::Value),
    ServerStatus(serde_json::Value),
    Ack,
    Hello {
        protocol: String,
        version: u64,
    },
    /// Legacy describe response, without an actions field. Kept for API compatibility.
    Parameters(Vec<Parameter>),
    /// Extended describe response, including an explicitly present actions array.
    Description {
        parameters: Vec<Parameter>,
        actions: Vec<ActionDescription>,
    },
    Measurement(Measurement),
    Subscriptions(Vec<String>),
    NoData {
        key: String,
    },
    Error(ServerError),
}

impl ResponseData {
    /// Parameters from either generation of the describe protocol.
    pub fn parameters(&self) -> Option<&[Parameter]> {
        match self {
            Self::Parameters(parameters) | Self::Description { parameters, .. } => Some(parameters),
            _ => None,
        }
    }

    /// Legacy servers describe no actions; non-describe responses return None.
    pub fn actions(&self) -> Option<&[ActionDescription]> {
        match self {
            Self::Parameters(_) => Some(&[]),
            Self::Description { actions, .. } => Some(actions),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Error,
    NoData,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    pub id: u64,
    pub data: ResponseData,
}

impl Response {
    pub fn status(&self) -> Status {
        match &self.data {
            ResponseData::NoData { .. } => Status::NoData,
            ResponseData::Error(_)
            | ResponseData::Measurement(Measurement {
                reading: Reading::Error(_),
                ..
            }) => Status::Error,
            _ => Status::Ok,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Response(Response),
    Measurement(Measurement),
    ServerError(ServerError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

// Raw fields preserve numeric literals and let nested objects reject duplicates too.
struct Object(BTreeMap<String, Box<RawValue>>);
impl<'de> Deserialize<'de> for Object {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor;
        impl<'de> Visitor<'de> for ObjectVisitor {
            type Value = Object;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with unique fields")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Object, M::Error> {
                let mut fields = BTreeMap::new();
                while let Some((key, value)) = map.next_entry::<String, Box<RawValue>>()? {
                    if fields.insert(key, value).is_some() {
                        return Err(M::Error::custom("duplicate field"));
                    }
                }
                Ok(Object(fields))
            }
        }
        deserializer.deserialize_map(ObjectVisitor)
    }
}

fn decode<T: DeserializeOwned>(text: &str) -> Result<T, ParseError> {
    serde_json::from_str(text).map_err(|e| ParseError(e.to_string()))
}

fn number(raw: &str) -> Result<Number, ParseError> {
    if raw.contains(['.', 'e', 'E']) {
        let value: f64 = decode(raw)?;
        if value.is_finite() {
            return Ok(Number::Float(value));
        }
        Err(ParseError("non-finite float".into()))
    } else {
        decode(raw).map(Number::Integer)
    }
}

impl Object {
    fn take<T: DeserializeOwned>(&mut self, key: &str) -> Result<T, ParseError> {
        let raw = self
            .0
            .remove(key)
            .ok_or_else(|| ParseError(format!("missing {key}")))?;
        decode(raw.get())
    }
    fn optional<T: DeserializeOwned>(&mut self, key: &str) -> Result<Option<T>, ParseError> {
        if self.0.contains_key(key) {
            self.take(key).map(Some)
        } else {
            Ok(None)
        }
    }
    fn bound(&mut self, key: &str) -> Result<Option<Number>, ParseError> {
        let raw: Box<RawValue> = self.take(key)?;
        if raw.get() == "null" {
            Ok(None)
        } else {
            number(raw.get()).map(Some)
        }
    }
    fn scalar(&mut self, key: &str) -> Result<ScalarValue, ParseError> {
        let raw: Box<RawValue> = self.take(key)?;
        match raw.get() {
            "true" => Ok(ScalarValue::Boolean(true)),
            "false" => Ok(ScalarValue::Boolean(false)),
            value => number(value).map(|value| match value {
                Number::Integer(value) => ScalarValue::Integer(value),
                Number::Float(value) => ScalarValue::Float(value),
            }),
        }
    }
    fn end(self) -> Result<(), ParseError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(ParseError("unexpected or incompatible fields".into()))
        }
    }
    fn measurement(&mut self, status: &str) -> Result<Measurement, ParseError> {
        let key = self.take("key")?;
        let completed_at_unix_ms = self.take("completed_at_unix_ms")?;
        let reading = match status {
            "ok" => {
                let value = self.scalar("value")?;
                let unit: String = self.take("unit")?;
                if matches!(value, ScalarValue::Boolean(_)) && !unit.is_empty() {
                    return Err(ParseError("Boolean unit must be empty".into()));
                }
                Reading::Value { value, unit }
            }
            "error" => Reading::Error(self.take("error")?),
            _ => return Err(ParseError("invalid measurement status".into())),
        };
        Ok(Measurement {
            key,
            completed_at_unix_ms,
            reading,
        })
    }
}

fn parameter(mut object: Object) -> Result<Parameter, ParseError> {
    let value_type = match object.take::<String>("type")?.as_str() {
        "integer" => ScalarType::Integer,
        "float" => ScalarType::Float,
        "boolean" => ScalarType::Boolean,
        _ => return Err(ParseError("invalid parameter type".into())),
    };
    let parameter = Parameter {
        key: object.take("key")?,
        value_type,
        min: object.bound("min")?,
        max: object.bound("max")?,
        unit: object.take("unit")?,
        writable: object.take("writable")?,
        poll_period_ns: object.take("poll_period_ns")?,
    };
    let valid_range = match (parameter.min, parameter.max, value_type) {
        (Some(Number::Integer(a)), Some(Number::Integer(b)), ScalarType::Integer) => a <= b,
        (Some(Number::Float(a)), Some(Number::Float(b)), ScalarType::Float) => a <= b,
        (None, None, ScalarType::Boolean) => parameter.unit.is_empty(),
        _ => false,
    };
    if !valid_range {
        return Err(ParseError("invalid parameter bounds".into()));
    }
    object.end()?;
    Ok(parameter)
}

fn action(mut object: Object) -> Result<ActionDescription, ParseError> {
    let action = ActionDescription {
        key: object.take("key")?,
        description: object.take("description")?,
    };
    object.end()?;
    Ok(action)
}

/// Decode one complete UTF-8 frame (without LF), bounded to 64 KiB.
/// Without request context, a successful `data` envelope retains the
/// historical `ResponseData::Components` representation.
pub fn parse_message(frame: &str) -> Result<Incoming, ParseError> {
    parse_message_for(frame, |_| false)
}

pub(super) fn parse_message_for(
    frame: &str,
    expects_server_status: impl FnOnce(u64) -> bool,
) -> Result<Incoming, ParseError> {
    if frame.len() > MAX_RESPONSE_FRAME_BYTES {
        return Err(ParseError("frame too long".into()));
    }
    let mut object: Object = decode(frame)?;
    let status: String = object.take("status")?;
    let result = if object.0.contains_key("event") {
        if object.take::<String>("event")? != "measurement" {
            return Err(ParseError("unknown event".into()));
        }
        Incoming::Measurement(object.measurement(&status)?)
    } else if object.0.contains_key("id") {
        let id = object.take("id")?;
        if id == 0 {
            return Err(ParseError("invalid response id".into()));
        }
        let data = match status.as_str() {
            "ok" if object.0.contains_key("data") => {
                if expects_server_status(id) {
                    let raw: Box<RawValue> = object.take("data")?;
                    ResponseData::ServerStatus(server_status(&raw).map_err(|error| {
                        ParseError(format!("invalid server_status data: {}", error.0))
                    })?)
                } else {
                    ResponseData::Components(object.take("data")?)
                }
            }
            "ok" if object.0.contains_key("protocol") => ResponseData::Hello {
                protocol: object.take("protocol")?,
                version: object.take("version")?,
            },
            "ok" if object.0.contains_key("parameters") => {
                let objects: Vec<Object> = object.take("parameters")?;
                let parameters = objects
                    .into_iter()
                    .map(parameter)
                    .collect::<Result<_, _>>()?;
                match object.optional::<Vec<Object>>("actions")? {
                    Some(objects) => ResponseData::Description {
                        parameters,
                        actions: objects.into_iter().map(action).collect::<Result<_, _>>()?,
                    },
                    None => ResponseData::Parameters(parameters),
                }
            }
            "ok" if object.0.contains_key("keys") => {
                ResponseData::Subscriptions(object.take("keys")?)
            }
            "ok" if object.0.contains_key("key") => {
                ResponseData::Measurement(object.measurement(&status)?)
            }
            "ok" => ResponseData::Ack,
            "no_data" => ResponseData::NoData {
                key: object.take("key")?,
            },
            "error" if object.0.contains_key("completed_at_unix_ms") => {
                ResponseData::Measurement(object.measurement(&status)?)
            }
            "error" => ResponseData::Error(ServerError {
                error: object.take("error")?,
                key: object.optional("key")?,
            }),
            _ => return Err(ParseError("invalid response status".into())),
        };
        Incoming::Response(Response { id, data })
    } else {
        if status != "error" {
            return Err(ParseError("missing response id".into()));
        }
        Incoming::ServerError(ServerError {
            error: object.take("error")?,
            key: object.optional("key")?,
        })
    };
    object.end()?;
    Ok(result)
}

// Check the known v1 fields without constructing a second set of subsystem
// models. Retain the original JSON, including any additional diagnostic fields.
fn server_status(raw: &RawValue) -> Result<serde_json::Value, ParseError> {
    let mut snapshot: Object = decode(raw.get())?;
    if let Some(mut server) = snapshot.take::<Option<Object>>("server")? {
        server.take::<String>("state")?;
        server.take::<Option<String>>("error")?;
        server.take::<u64>("uptime_ms")?;
        server.take::<u64>("active_clients")?;
        let mut listeners: Object = server.take("listeners")?;
        for transport in ["tcp", "websocket"] {
            let mut listener: Object = listeners.take(transport)?;
            listener.take::<String>("state")?;
            listener.take::<Option<String>>("address")?;
            listener.take::<Option<String>>("error")?;
        }
    }
    for mut port in snapshot.take::<Vec<Object>>("ports")? {
        port.take::<String>("id")?;
        port.take::<String>("state")?;
        port.take::<Option<String>>("reason")?;
        port.take::<Option<u64>>("loss_epoch")?;
        port.take::<Option<u64>>("last_success_unix_ms")?;
    }
    for mut device in snapshot.take::<Vec<Object>>("devices")? {
        device.take::<String>("id")?;
        device.take::<String>("port")?;
        device.take::<String>("state")?;
        device.take::<Option<String>>("reason")?;
    }
    for mut component in snapshot.take::<Vec<Object>>("processing")? {
        component.take::<String>("name")?;
        component.take::<String>("type_id")?;
        component.take::<String>("state")?;
        component.take::<Option<String>>("error")?;
    }
    if let Some(mut recorder) = snapshot.take::<Option<Object>>("recorder")? {
        let enabled: bool = recorder.take("enabled")?;
        recorder.take::<String>("state")?;
        let session_id: Option<u64> = recorder.take("session_id")?;
        recorder.take::<Option<String>>("error")?;
        let losses: Option<Object> = recorder.take("losses")?;
        if enabled && (session_id.is_none() || losses.is_none()) {
            return Err(ParseError(
                "enabled recorder requires a session and losses".into(),
            ));
        }
        for field in ["audit_enabled", "measurements_enabled", "audit_incomplete"] {
            if enabled {
                recorder.take::<bool>(field)?;
            } else {
                recorder.optional::<bool>(field)?;
            }
        }
        if let Some(mut losses) = losses {
            for field in [
                "dropped_events",
                "dropped_audit_events",
                "dropped_data_lost_events",
                "rejected_invalid_data",
            ] {
                losses.take::<u64>(field)?;
            }
        }
    }
    decode(raw.get())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn diagnostics_validate_known_fields_and_preserve_the_snapshot() {
        let active = json!({
            "server":{"state":"running","error":null,"uptime_ms":u64::MAX,"active_clients":1,
                      "listeners":{"tcp":{"state":"accepting","address":"127.0.0.1:7240","error":null},
                                   "websocket":{"state":"disabled","address":null,"error":null}}},
            "ports":[{"id":"device-port","state":"unavailable","reason":"offline",
                      "loss_epoch":null,"last_success_unix_ms":null}],
            "devices":[{"id":"device","port":"device-port","state":"unavailable","reason":"offline"}],
            "processing":[{"name":"filter","type_id":"ema","state":"running","error":null}],
            "recorder":{"enabled":true,"state":"running","session_id":1,"error":null,
                        "audit_enabled":true,"measurements_enabled":false,"audit_incomplete":true,
                        "losses":{"dropped_events":u64::MAX,"dropped_audit_events":0,
                                  "dropped_data_lost_events":0,"rejected_invalid_data":0}}
        });
        let frame = |value| json!({"id":2,"status":"ok","data":value}).to_string();
        let parse = |value| parse_message_for(&frame(value), |id| id == 2);
        let mut disabled = active.clone();
        disabled["recorder"] = json!({"enabled":false,"state":"disabled","session_id":null,
                                      "losses":null,"error":null});
        for snapshot in [&active, &disabled] {
            assert_eq!(
                parse(snapshot.clone()).unwrap(),
                Incoming::Response(Response {
                    id: 2,
                    data: ResponseData::ServerStatus(snapshot.clone()),
                })
            );
        }
        assert!(matches!(
            parse_message(&frame(active.clone())).unwrap(),
            Incoming::Response(Response {
                data: ResponseData::Components(_),
                ..
            })
        ));

        for (parent, field, value) in [
            ("/server", "uptime_ms", json!(-1)),
            ("/server/listeners/tcp", "address", json!(1)),
            ("/ports/0", "loss_epoch", json!(1.5)),
            ("/devices/0", "port", json!(null)),
            ("/processing/0", "error", json!([])),
            ("/recorder", "audit_enabled", json!(null)),
            ("/recorder", "losses", json!(null)),
            ("/recorder/losses", "rejected_invalid_data", json!("0")),
        ] {
            let mut invalid = active.clone();
            invalid.pointer_mut(parent).unwrap()[field] = value;
            assert!(parse(invalid).is_err(), "{parent}/{field}");
        }
        let mut missing = active;
        missing["recorder"]
            .as_object_mut()
            .unwrap()
            .remove("audit_incomplete");
        assert!(parse(missing).is_err());
    }
}
