//! Numeric plot history. TCP observations stay in Rust, including their metadata.
use crate::tcp_client::{Measurement, Reading, ScalarValue};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};

pub const MAX_POINTS: usize = 10_000;
pub const MAIN_PANE: &str = "main";

#[derive(Debug)]
pub enum PlotCommand {
    Add {
        name: String,
        unit: String,
    },
    Point {
        name: String,
        time: f64,
        value: f64,
    },
    Clear {
        name: String,
    },
    Bind {
        name: String,
        key: String,
    },
    Unbind {
        name: String,
    },
    Remove {
        name: String,
    },
    PaneAdd {
        id: String,
        title: String,
    },
    PaneRename {
        id: String,
        title: String,
    },
    PaneRemove {
        id: String,
    },
    SetPane {
        name: String,
        id: String,
    },
    SetColor {
        name: String,
        color: Option<[u8; 3]>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlotPane {
    pub id: String,
    pub title: String,
}

impl PlotPane {
    pub(crate) fn initial() -> Arc<Vec<Self>> {
        Arc::new(vec![Self {
            id: MAIN_PANE.into(),
            title: "Measurements".into(),
        }])
    }
}

pub(crate) fn pane_id(id: &str) -> Result<(), String> {
    if id.trim().is_empty() {
        return Err("Pane ID cannot be empty".into());
    }
    Ok(())
}

pub(crate) fn pane_title(title: &str) -> Result<(), String> {
    if title.trim().is_empty() {
        return Err("Pane title cannot be empty".into());
    }
    Ok(())
}

pub(crate) fn parse_color(color: &str) -> Result<[u8; 3], String> {
    let hex = color
        .strip_prefix('#')
        .filter(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("Color must have the format #RRGGBB")?;
    let [_, r, g, b] = u32::from_str_radix(hex, 16)
        .map_err(|e| e.to_string())?
        .to_be_bytes();
    Ok([r, g, b])
}

pub struct PlotSample {
    pub xy: [f64; 2],
    /// One shared observation for every curve receiving this sample; retains
    /// exact integer values, Unix milliseconds, source and unit.
    pub measurement: Option<Arc<Measurement>>,
    pub break_before: bool,
}

pub struct PlotSeries {
    pub unit: String,
    pub key: Option<String>,
    pub points: VecDeque<PlotSample>,
    pub color_index: usize,
    pub error: Option<String>,
    pane: String,
    color: Option<[u8; 3]>,
    next_break: bool,
}
impl PlotSeries {
    fn reject_boolean(&mut self, name: &str, key: &str) -> Option<String> {
        let error = format!("{name}: Boolean signal {key} cannot be displayed on a numeric curve");
        let changed = self.error.as_ref() != Some(&error);
        self.error = Some(error.clone());
        self.next_break = true;
        changed.then_some(error)
    }

    fn new(unit: String, color_index: usize) -> Self {
        Self {
            unit,
            key: None,
            points: VecDeque::new(),
            color_index,
            error: None,
            pane: MAIN_PANE.into(),
            color: None,
            next_break: true,
        }
    }
    fn push(&mut self, xy: [f64; 2], measurement: Option<Arc<Measurement>>) {
        if self.points.len() == MAX_POINTS {
            self.points.pop_front();
        }
        // Never connect manual coordinates with Unix-time observations.
        let changed_source = self
            .points
            .back()
            .is_some_and(|p| p.measurement.is_some() != measurement.is_some());
        self.points.push_back(PlotSample {
            xy,
            measurement,
            break_before: self.next_break || changed_source,
        });
        self.next_break = false;
    }
    /// Ranges used by the renderer; no line crosses a discontinuity.
    pub fn segments(&self) -> Vec<std::ops::Range<usize>> {
        let mut starts = vec![0];
        for (index, point) in self.points.iter().enumerate().skip(1) {
            if point.break_before {
                starts.push(index);
            }
        }
        starts.push(self.points.len());
        starts
            .windows(2)
            .filter(|w| w[0] < w[1])
            .map(|w| w[0]..w[1])
            .collect()
    }
    pub fn sample_unit(&self, index: usize) -> &str {
        match self.points[index]
            .measurement
            .as_deref()
            .map(|m| &m.reading)
        {
            Some(Reading::Value { unit, .. }) => unit,
            _ => &self.unit,
        }
    }

    pub fn pane(&self) -> &str {
        &self.pane
    }

    pub fn color(&self) -> Option<[u8; 3]> {
        self.color
    }
}

pub struct PlotState {
    pub series: BTreeMap<String, PlotSeries>,
    panes: Arc<Vec<PlotPane>>,
    pane_generations: BTreeMap<String, u64>,
    last_pane_generation: u64,
}

impl Default for PlotState {
    fn default() -> Self {
        Self {
            series: BTreeMap::new(),
            panes: PlotPane::initial(),
            pane_generations: BTreeMap::new(),
            last_pane_generation: 0,
        }
    }
}

impl PlotState {
    pub fn panes(&self) -> &[PlotPane] {
        &self.panes
    }

    pub(crate) fn pane_snapshot(&self) -> Arc<Vec<PlotPane>> {
        self.panes.clone()
    }

    /// Distinguish a replacement from the old pane even between GUI frames.
    pub(crate) fn pane_generation(&self, id: &str) -> u64 {
        self.pane_generations.get(id).copied().unwrap_or_default()
    }

    fn pane_index(&self, id: &str) -> Result<usize, String> {
        self.panes
            .iter()
            .position(|pane| pane.id == id)
            .ok_or_else(|| format!("Unknown plot pane: {id}"))
    }

    fn series_mut(&mut self, name: &str) -> Result<&mut PlotSeries, String> {
        self.series
            .get_mut(name)
            .ok_or_else(|| format!("Unknown curve: {name}"))
    }

    pub fn apply(&mut self, command: PlotCommand) -> Result<(), String> {
        match command {
            PlotCommand::Add { name, unit } => {
                let index = self.series.len();
                let series = self
                    .series
                    .entry(name)
                    .or_insert_with(|| PlotSeries::new(unit.clone(), index));
                if series.unit != unit {
                    series.next_break = true;
                }
                series.unit = unit;
            }
            PlotCommand::Point { name, time, value } => {
                let index = self.series.len();
                self.series
                    .entry(name)
                    .or_insert_with(|| PlotSeries::new(String::new(), index))
                    .push([time, value], None);
            }
            PlotCommand::Clear { name } => {
                if let Some(series) = self.series.get_mut(&name) {
                    series.points.clear();
                    series.next_break = true;
                }
            }
            PlotCommand::Bind { name, key } => {
                let series = self.series_mut(&name)?;
                if series.key.as_ref() != Some(&key) {
                    series.next_break = true;
                }
                series.key = Some(key);
                series.error = None;
            }
            PlotCommand::Unbind { name } => {
                let series = self.series_mut(&name)?;
                series.key = None;
                series.next_break = true;
                series.error = None;
            }
            PlotCommand::Remove { name } => {
                self.series.remove(&name);
            }
            PlotCommand::PaneAdd { id, title } => {
                pane_id(&id)?;
                pane_title(&title)?;
                if self.panes.iter().all(|pane| pane.id != id) {
                    self.last_pane_generation += 1;
                    self.pane_generations
                        .insert(id.clone(), self.last_pane_generation);
                    Arc::make_mut(&mut self.panes).push(PlotPane { id, title });
                }
            }
            PlotCommand::PaneRename { id, title } => {
                pane_title(&title)?;
                let index = self.pane_index(&id)?;
                Arc::make_mut(&mut self.panes)[index].title = title;
            }
            PlotCommand::PaneRemove { id } => {
                if id == MAIN_PANE {
                    return Err("Cannot remove the main plot pane".into());
                }
                let index = self.pane_index(&id)?;
                Arc::make_mut(&mut self.panes).remove(index);
                self.pane_generations.remove(&id);
                for series in self.series.values_mut().filter(|series| series.pane == id) {
                    series.pane = MAIN_PANE.into();
                }
            }
            PlotCommand::SetPane { name, id } => {
                self.pane_index(&id)?;
                self.series_mut(&name)?.pane = id;
            }
            PlotCommand::SetColor { name, color } => {
                self.series_mut(&name)?.color = color;
            }
        }
        Ok(())
    }
    pub fn break_key(&mut self, key: &str) {
        for series in self
            .series
            .values_mut()
            .filter(|s| s.key.as_deref() == Some(key))
        {
            series.next_break = true;
        }
    }
    pub fn break_bound(&mut self) {
        for series in self.series.values_mut().filter(|s| s.key.is_some()) {
            series.next_break = true;
        }
    }
    /// Also reject a newly added binding when the latest observation is already Boolean.
    pub(crate) fn reject_boolean_binding(&mut self, name: &str) -> Option<String> {
        let series = self.series.get_mut(name)?;
        let key = series.key.clone()?;
        series.reject_boolean(name, &key)
    }
    /// Returns type/unit mismatch messages; instrument errors are retained per curve.
    pub fn measurement(&mut self, measurement: Measurement) -> Vec<String> {
        self.measurement_shared(&Arc::new(measurement))
    }

    pub(crate) fn measurement_shared(&mut self, observation: &Arc<Measurement>) -> Vec<String> {
        let mut errors = Vec::new();
        for (name, series) in &mut self.series {
            if series.key.as_deref() != Some(&observation.key) {
                continue;
            }
            match &observation.reading {
                Reading::Error(error) => {
                    series.error = Some(error.clone());
                    series.next_break = true;
                }
                Reading::Value { value, unit } => {
                    let value = match value {
                        ScalarValue::Integer(v) => *v as f64,
                        ScalarValue::Float(v) => *v,
                        ScalarValue::Boolean(_) => {
                            if let Some(error) = series.reject_boolean(name, &observation.key) {
                                errors.push(error);
                            }
                            continue;
                        }
                    };
                    if unit != &series.unit {
                        let error = format!(
                            "{name}: unit mismatch for {}: expected {:?}, received {:?}",
                            observation.key, series.unit, unit
                        );
                        if series.error.as_ref() != Some(&error) {
                            errors.push(error.clone());
                        }
                        series.error = Some(error);
                        series.next_break = true;
                        continue;
                    }
                    series.push(
                        [observation.completed_at_unix_ms as f64 / 1000.0, value],
                        Some(observation.clone()),
                    );
                    series.error = None;
                }
            }
        }
        errors
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_order_rename_duplicates_and_invalid_commands() {
        let mut plots = PlotState::default();
        assert_eq!(plots.panes()[0].id, MAIN_PANE);
        for (id, title) in [("z", "First"), ("a", "Second"), ("z", "Ignored")] {
            plots
                .apply(PlotCommand::PaneAdd {
                    id: id.into(),
                    title: title.into(),
                })
                .unwrap();
        }
        assert_eq!(plots.panes()[1].title, "First");
        plots
            .apply(PlotCommand::PaneRename {
                id: "z".into(),
                title: "New title".into(),
            })
            .unwrap();
        assert_eq!(plots.panes()[1].title, "New title");

        for (command, diagnostic) in [
            (
                PlotCommand::PaneAdd {
                    id: " \t".into(),
                    title: "Title".into(),
                },
                "Pane ID cannot be empty",
            ),
            (
                PlotCommand::PaneRename {
                    id: "z".into(),
                    title: " ".into(),
                },
                "Pane title cannot be empty",
            ),
            (
                PlotCommand::PaneRename {
                    id: "unknown".into(),
                    title: "Title".into(),
                },
                "Unknown plot pane: unknown",
            ),
            (
                PlotCommand::PaneRemove {
                    id: "unknown".into(),
                },
                "Unknown plot pane: unknown",
            ),
            (
                PlotCommand::PaneRemove {
                    id: MAIN_PANE.into(),
                },
                "Cannot remove the main plot pane",
            ),
            (
                PlotCommand::SetPane {
                    name: "unknown".into(),
                    id: "z".into(),
                },
                "Unknown curve: unknown",
            ),
            (
                PlotCommand::SetColor {
                    name: "unknown".into(),
                    color: None,
                },
                "Unknown curve: unknown",
            ),
        ] {
            assert_eq!(plots.apply(command).unwrap_err(), diagnostic);
        }
        let ids: Vec<_> = plots.panes().iter().map(|pane| pane.id.as_str()).collect();
        assert_eq!(ids, [MAIN_PANE, "z", "a"]);
        assert_eq!(plots.panes()[1].title, "New title");
    }

    #[test]
    fn moves_colors_and_pane_deletion_preserve_sample_storage_and_breaks() {
        let mut plots = PlotState::default();
        for command in [
            PlotCommand::Add {
                name: "Heater".into(),
                unit: "degC".into(),
            },
            PlotCommand::Bind {
                name: "Heater".into(),
                key: "heater".into(),
            },
            PlotCommand::PaneAdd {
                id: "other".into(),
                title: "Other".into(),
            },
        ] {
            plots.apply(command).unwrap();
        }
        let observation = |time| Measurement {
            key: "heater".into(),
            completed_at_unix_ms: time,
            reading: Reading::Value {
                value: ScalarValue::Integer(i64::MAX),
                unit: "degC".into(),
            },
        };
        assert!(plots.measurement(observation(1_234)).is_empty());
        plots.break_key("heater");
        let series = &plots.series["Heater"];
        assert_eq!(series.pane(), MAIN_PANE);
        let points = series.points.as_slices().0.as_ptr();
        let original = series.points[0].measurement.clone().unwrap();
        let automatic = series.color_index;
        assert_eq!(
            plots
                .apply(PlotCommand::SetPane {
                    name: "Heater".into(),
                    id: "missing".into()
                })
                .unwrap_err(),
            "Unknown plot pane: missing"
        );
        plots
            .apply(PlotCommand::SetPane {
                name: "Heater".into(),
                id: "other".into(),
            })
            .unwrap();
        plots
            .apply(PlotCommand::PaneAdd {
                id: "other".into(),
                title: "Ignored".into(),
            })
            .unwrap();
        assert_eq!(plots.series["Heater"].pane(), "other");
        for expected in [Some([1, 2, 3]), Some([127, 128, 255]), None] {
            plots
                .apply(PlotCommand::SetColor {
                    name: "Heater".into(),
                    color: expected,
                })
                .unwrap();
            assert_eq!(plots.series["Heater"].color(), expected);
        }
        let series = &plots.series["Heater"];
        assert_eq!(series.points.as_slices().0.as_ptr(), points);
        assert_eq!(series.points[0].xy, [1.234, i64::MAX as f64]);
        assert!(Arc::ptr_eq(
            series.points[0].measurement.as_ref().unwrap(),
            &original
        ));
        assert_eq!(series.key.as_deref(), Some("heater"));
        assert_eq!(series.unit, "degC");
        assert_eq!(series.color_index, automatic);
        assert!(plots.measurement(observation(2_345)).is_empty());
        assert_eq!(plots.series["Heater"].segments(), [0..1, 1..2]);
        plots
            .apply(PlotCommand::PaneRemove { id: "other".into() })
            .unwrap();
        assert!(plots.measurement(observation(3_456)).is_empty());
        let series = &plots.series["Heater"];
        assert_eq!(series.pane(), MAIN_PANE);
        assert_eq!(series.segments(), [0..1, 1..3]);
        assert_eq!(
            series.points[1]
                .measurement
                .as_ref()
                .unwrap()
                .completed_at_unix_ms,
            2_345
        );
        assert_eq!(series.sample_unit(2), "degC");
        assert_eq!(plots.panes().len(), 1);
    }

    #[test]
    fn color_format_is_exact_and_case_insensitive() {
        assert_eq!(parse_color("#e5737A").unwrap(), [229, 115, 122]);
        assert_eq!(parse_color("#000000").unwrap(), [0, 0, 0]);
        for bad in [
            "",
            "E57373",
            "#E57",
            "#E57373ff",
            "#E5737z",
            "#+12345",
            "#E5é73",
            "#E57373 ",
        ] {
            assert!(parse_color(bad).is_err(), "accepted {bad:?}");
        }
    }
}
