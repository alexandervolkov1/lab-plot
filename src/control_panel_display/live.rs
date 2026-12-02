use std::time::Instant;

use eframe::egui;
use lab_plot::{
    control_panels::{ControlKind, IndicatorColors, MeasurementBinding, ReadoutFormat},
    integration::IndicatorMeasurements,
    tcp_client::{Reading, ScalarValue},
};

#[derive(Debug, PartialEq)]
enum Observation<'a> {
    Fresh(ScalarValue, &'a str),
    Stale(ScalarValue, &'a str),
    NoData,
    NotSubscribed,
    Disconnected,
    StreamError(&'a str),
    ReadError(&'a str),
    TypeMismatch(&'static str),
}

impl Observation<'_> {
    fn status(&self) -> (&'static str, Option<&str>) {
        match self {
            Self::Fresh(..) => ("", None),
            Self::Stale(..) => ("Stale", Some("The observation exceeded the maximum age")),
            Self::NoData => ("No data", Some("Waiting for the first observation")),
            Self::NotSubscribed => (
                "Not subscribed",
                Some("No confirmed subscription for this key"),
            ),
            Self::Disconnected => ("Disconnected", Some("The connection is unavailable")),
            Self::StreamError(reason) => ("Stream error", Some(reason)),
            Self::ReadError(reason) => ("Read error", Some(reason)),
            Self::TypeMismatch(reason) => ("Type mismatch", Some(reason)),
        }
    }
}

fn observe<'a>(
    source: &'a IndicatorMeasurements,
    binding: &MeasurementBinding,
    now: Instant,
    only_boolean: bool,
) -> Observation<'a> {
    let entries = match source {
        IndicatorMeasurements::Disconnected => return Observation::Disconnected,
        IndicatorMeasurements::StreamError(error) => return Observation::StreamError(error),
        IndicatorMeasurements::Ready(entries) => entries,
    };
    let entry = match entries.get(&binding.key) {
        None => return Observation::NotSubscribed,
        Some(None) => return Observation::NoData,
        Some(Some(entry)) => entry,
    };
    match &entry.measurement.reading {
        Reading::Error(error) => Observation::ReadError(error),
        Reading::Value { value, unit } => {
            if only_boolean && !matches!(value, ScalarValue::Boolean(_)) {
                return Observation::TypeMismatch("Indicator requires a Boolean observation");
            }
            if entry.age_at(now) > binding.max_age {
                Observation::Stale(*value, unit)
            } else {
                Observation::Fresh(*value, unit)
            }
        }
    }
}

pub(super) fn show(
    ui: &mut egui::Ui,
    kind: &ControlKind,
    label: &str,
    binding: Option<&MeasurementBinding>,
    format: ReadoutFormat,
    source: &IndicatorMeasurements,
    now: Instant,
) {
    let indicator = matches!(kind, ControlKind::Indicator { .. });
    let observation = binding.map(|binding| observe(source, binding, now, indicator));
    ui.label(label);
    match kind {
        ControlKind::Readout(manual) => match &observation {
            None => {
                ui.strong(manual);
            }
            Some(Observation::Fresh(value, unit) | Observation::Stale(value, unit)) => {
                let mut text = scalar_text(*value, format);
                if !unit.is_empty() {
                    text.push(' ');
                    text.push_str(unit);
                }
                if matches!(observation, Some(Observation::Stale(..))) {
                    ui.weak(text);
                } else {
                    ui.strong(text);
                }
            }
            _ => (),
        },
        ControlKind::Indicator { value, colors } => {
            let current = match observation {
                None => Some(*value),
                Some(Observation::Fresh(ScalarValue::Boolean(value), _)) => Some(value),
                _ => None,
            };
            lamp(ui, current, *colors);
            if let Some(value) = current {
                ui.strong(if value { "True" } else { "False" });
            } else if let Some(Observation::Stale(ScalarValue::Boolean(value), _)) = observation {
                ui.weak(if value {
                    "Last value true"
                } else {
                    "Last value false"
                });
            }
        }
        _ => unreachable!("only passive controls have observations"),
    }
    if let Some(observation) = observation {
        let (status, reason) = observation.status();
        if let Some(reason) = reason {
            ui.colored_label(ui.visuals().warn_fg_color, status)
                .on_hover_text(reason);
        }
    }
}

fn lamp(ui: &mut egui::Ui, value: Option<bool>, colors: IndicatorColors) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
    let outline = ui.visuals().text_color();
    if let Some(value) = value {
        let [r, g, b] = if value {
            colors.when_true
        } else {
            colors.when_false
        };
        ui.painter().circle(
            rect.center(),
            5.0,
            egui::Color32::from_rgb(r, g, b),
            egui::Stroke::new(1.0, outline),
        );
    } else {
        ui.painter()
            .circle_stroke(rect.center(), 5.0, egui::Stroke::new(1.0, outline));
        ui.painter().line_segment(
            [
                rect.center() - egui::vec2(2.0, 0.0),
                rect.center() + egui::vec2(2.0, 0.0),
            ],
            egui::Stroke::new(1.0, outline),
        );
    }
}

fn scalar_text(value: ScalarValue, format: ReadoutFormat) -> String {
    match (value, format) {
        (ScalarValue::Boolean(value), _) => value.to_string(),
        (ScalarValue::Float(value), ReadoutFormat::Auto) => value.to_string(),
        (ScalarValue::Float(value), ReadoutFormat::Fixed(precision)) => {
            format!("{value:.precision$}")
        }
        (ScalarValue::Float(value), ReadoutFormat::Scientific(precision)) => {
            format!("{value:.precision$e}")
        }
        (ScalarValue::Float(value), ReadoutFormat::Engineering(precision)) => {
            let magnitude = value.abs();
            // Round at the greatest precision the engineering order can need.
            // If that carries into a new engineering order, any coarser
            // rounding of the original magnitude will end at the same boundary.
            let max_digits = precision + 2;
            let precise = format!("{magnitude:.max_digits$e}");
            let (_, exponent) = scientific_parts(&precise);
            let digits_after_dot = precision + exponent.rem_euclid(3) as usize;
            let rounded = if digits_after_dot == max_digits {
                precise
            } else {
                format!("{magnitude:.digits_after_dot$e}")
            };
            let (mantissa, exponent) = scientific_parts(&rounded);
            exponential(
                value.is_sign_negative(),
                mantissa.replace('.', ""),
                exponent,
                precision,
                true,
            )
        }
        (ScalarValue::Integer(value), ReadoutFormat::Auto) => value.to_string(),
        (ScalarValue::Integer(value), ReadoutFormat::Fixed(0)) => value.to_string(),
        (ScalarValue::Integer(value), ReadoutFormat::Fixed(precision)) => {
            format!("{value}.{}", "0".repeat(precision))
        }
        (ScalarValue::Integer(value), ReadoutFormat::Scientific(precision)) => {
            integer_exponential(value, precision, false)
        }
        (ScalarValue::Integer(value), ReadoutFormat::Engineering(precision)) => {
            integer_exponential(value, precision, true)
        }
    }
}

fn scientific_parts(text: &str) -> (&str, i32) {
    let (mantissa, exponent) = text.split_once('e').expect("finite scientific number");
    (mantissa, exponent.parse().expect("scientific exponent"))
}

fn integer_exponential(value: i64, precision: usize, engineering: bool) -> String {
    let magnitude = value.unsigned_abs();
    let decimal = magnitude.to_string();
    let mut exponent = decimal.len() as i32 - 1;
    let before_dot = if engineering {
        exponent.rem_euclid(3) as usize + 1
    } else {
        1
    };
    let significant = before_dot + precision;
    let digits = if decimal.len() > significant {
        let divisor = 10_u64.pow((decimal.len() - significant) as u32);
        let quotient = magnitude / divisor;
        let remainder = magnitude % divisor;
        let round_up = remainder > divisor / 2 || (remainder == divisor / 2 && quotient % 2 == 1);
        let rounded = (quotient + u64::from(round_up)).to_string();
        exponent += (rounded.len() - significant) as i32;
        rounded
    } else {
        decimal
    };
    exponential(
        value.is_negative(),
        digits,
        exponent,
        precision,
        engineering,
    )
}

fn exponential(
    negative: bool,
    digits: String,
    exponent: i32,
    precision: usize,
    engineering: bool,
) -> String {
    let offset = if engineering {
        exponent.rem_euclid(3)
    } else {
        0
    };
    let before_dot = offset as usize + 1;
    let width = before_dot + precision;
    // A carry can change both the exponent and the position of the decimal point.
    // Any digits discarded here are trailing zeros from that carry.
    let mut digits = format!("{:0<width$}", &digits[..digits.len().min(width)]);
    if precision > 0 {
        digits.insert(before_dot, '.');
    }
    let sign = if negative { "-" } else { "" };
    format!("{sign}{digits}e{}", exponent - offset)
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::Arc, time::Duration};

    use lab_plot::{measurements::CurrentMeasurement, tcp_client::Measurement};

    use super::*;

    #[test]
    fn decimal_formats_preserve_integer_precision_and_normalize_carries() {
        use ReadoutFormat::*;
        use ScalarValue::*;

        for (value, format, expected) in [
            (Float(0.0367), Auto, "0.0367"),
            (Float(0.0367), Fixed(2), "0.04"),
            (Float(0.0367), Fixed(5), "0.03670"),
            (Float(0.0367), Scientific(3), "3.670e-2"),
            (Float(0.0367), Engineering(3), "36.700e-3"),
            (Float(-0.0367), Engineering(3), "-36.700e-3"),
            (Float(0.0), Engineering(3), "0.000e0"),
            (Float(-0.0), Scientific(1), "-0.0e0"),
            (Float(9.9999), Scientific(2), "1.00e1"),
            (Float(9.9999), Engineering(2), "10.00e0"),
            (Float(999.9999), Engineering(2), "1.00e3"),
            (Float(0.0009999999), Engineering(2), "1.00e-3"),
            (
                Float(0.9999999999999999),
                Engineering(15),
                "999.999999999999889e-3",
            ),
            (Float(f64::from_bits(1)), Engineering(3), "4.941e-324"),
            (Float(f64::MAX), Engineering(3), "179.769e306"),
            (Integer(9_007_199_254_740_993), Auto, "9007199254740993"),
            (
                Integer(9_007_199_254_740_993),
                Scientific(15),
                "9.007199254740993e15",
            ),
            (Integer(i64::MAX), Fixed(2), "9223372036854775807.00"),
            (Integer(i64::MIN), Fixed(2), "-9223372036854775808.00"),
            (Integer(i64::MAX), Engineering(15), "9.223372036854776e18"),
            (Integer(i64::MIN), Scientific(15), "-9.223372036854776e18"),
            (Integer(-999_999), Engineering(1), "-1.0e6"),
            (Integer(15), Scientific(0), "2e1"),
            (Integer(25), Scientific(0), "2e1"),
            (Integer(0), Engineering(2), "0.00e0"),
            (Boolean(false), Scientific(3), "false"),
        ] {
            assert_eq!(
                scalar_text(value, format),
                expected,
                "{value:?}, {format:?}"
            );
        }
    }

    #[test]
    fn observation_states_distinguish_availability_validity_and_age() {
        let binding = MeasurementBinding {
            key: "x".into(),
            max_age: Duration::from_millis(5),
        };
        let now = Instant::now();
        assert_eq!(
            observe(&IndicatorMeasurements::Disconnected, &binding, now, true),
            Observation::Disconnected
        );
        assert_eq!(
            observe(
                &IndicatorMeasurements::StreamError("overflow".into()),
                &binding,
                now,
                true
            ),
            Observation::StreamError("overflow")
        );
        assert_eq!(
            observe(
                &IndicatorMeasurements::Ready(BTreeMap::new()),
                &binding,
                now,
                true
            ),
            Observation::NotSubscribed
        );
        assert_eq!(
            observe(
                &IndicatorMeasurements::Ready(BTreeMap::from([("x".into(), None)])),
                &binding,
                now,
                true
            ),
            Observation::NoData
        );
        let sample = |reading| {
            IndicatorMeasurements::Ready(BTreeMap::from([(
                "x".into(),
                Some(CurrentMeasurement {
                    measurement: Arc::new(Measurement {
                        key: "x".into(),
                        completed_at_unix_ms: 0,
                        reading,
                    }),
                    received_at: now,
                    connection: 1,
                    sequence: 2,
                }),
            )]))
        };
        assert_eq!(
            observe(
                &sample(Reading::Error("offline".into())),
                &binding,
                now,
                true
            ),
            Observation::ReadError("offline")
        );
        for value in [
            ScalarValue::Integer(0),
            ScalarValue::Float(1.0),
            ScalarValue::Boolean(false),
        ] {
            let source = sample(Reading::Value {
                value,
                unit: "unit".into(),
            });
            let fresh = Observation::Fresh(value, "unit");
            assert_eq!(observe(&source, &binding, now, false), fresh);
            assert_eq!(
                observe(&source, &binding, now + binding.max_age, false),
                fresh
            );
            assert_eq!(
                observe(&source, &binding, now + binding.max_age * 2, false),
                Observation::Stale(value, "unit")
            );
            if matches!(value, ScalarValue::Boolean(_)) {
                assert_eq!(observe(&source, &binding, now, true), fresh);
                assert_eq!(
                    observe(&source, &binding, now + binding.max_age * 2, true),
                    Observation::Stale(value, "unit")
                );
            } else {
                assert!(matches!(
                    observe(&source, &binding, now, true),
                    Observation::TypeMismatch(_)
                ));
            }
        }
    }
}
