use std::{fmt, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CallbackId(pub(crate) u64);

impl fmt::Display for CallbackId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CallbackArgs {
    None,
    Number(f64),
    Boolean(bool),
}

impl CallbackArgs {
    pub(crate) fn value(self) -> Option<ControlValue> {
        match self {
            Self::None => None,
            Self::Number(value) => Some(ControlValue::Number(value)),
            Self::Boolean(value) => Some(ControlValue::Boolean(value)),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ControlValue {
    Number(f64),
    Boolean(bool),
    Text(String),
}

#[derive(Clone, Debug)]
pub enum ControlKind {
    Button,
    Number {
        value: f64,
        draft: f64,
        min: f64,
        max: f64,
        step: f64,
    },
    Toggle(bool),
    Readout(String),
    Indicator {
        value: bool,
        colors: IndicatorColors,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndicatorColors {
    pub when_true: [u8; 3],
    pub when_false: [u8; 3],
}

impl Default for IndicatorColors {
    fn default() -> Self {
        Self {
            when_true: [76, 175, 80],
            when_false: [128, 128, 128],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeasurementBinding {
    pub key: String,
    pub max_age: Duration,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReadoutFormat {
    #[default]
    Auto,
    Fixed(usize),
    Scientific(usize),
    Engineering(usize),
}

impl ControlKind {
    pub(crate) fn number(value: f64, min: f64, max: f64, step: f64) -> Result<Self, String> {
        if ![value, min, max, step].iter().all(|n| n.is_finite()) {
            return Err("Number parameters must be finite".into());
        }
        if min > max || !(min..=max).contains(&value) || step <= 0.0 {
            return Err("Number requires min <= value <= max and a positive step".into());
        }
        Ok(Self::Number {
            value,
            draft: value,
            min,
            max,
            step,
        })
    }

    pub(crate) fn validate_value(&self, value: &ControlValue) -> Result<(), String> {
        match (self, value) {
            (Self::Number { min, max, .. }, ControlValue::Number(n)) => {
                if !n.is_finite() || !(min..=max).contains(&n) {
                    return Err(format!("Number must be finite and in [{min}, {max}]"));
                }
            }
            (Self::Toggle(_) | Self::Indicator { .. }, ControlValue::Boolean(_))
            | (Self::Readout(_), ControlValue::Text(_)) => {}
            (Self::Button, _) => return Err("A button has no value".into()),
            _ => return Err("Value type does not match the control".into()),
        }
        Ok(())
    }

    fn set_value(&mut self, value: ControlValue) {
        match (self, value) {
            (Self::Number { value, draft, .. }, ControlValue::Number(n)) => {
                *value = n;
                *draft = n;
            }
            (Self::Toggle(value) | Self::Indicator { value, .. }, ControlValue::Boolean(b)) => {
                *value = b;
            }
            (Self::Readout(value), ControlValue::Text(text)) => *value = text,
            _ => unreachable!("value was validated"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Control {
    pub id: String,
    pub label: String,
    pub enabled: bool,
    pub kind: ControlKind,
    pub callback: Option<CallbackId>,
    pub feedback: Option<Result<String, String>>,
    pub binding: Option<MeasurementBinding>,
    pub format: ReadoutFormat,
    pub(crate) explicit_revision: u64,
}

impl Control {
    pub(crate) fn new(
        id: String,
        label: String,
        kind: ControlKind,
        callback: Option<CallbackId>,
    ) -> Self {
        Self {
            id,
            label,
            kind,
            callback,
            enabled: true,
            feedback: None,
            binding: None,
            format: ReadoutFormat::default(),
            explicit_revision: 0,
        }
    }

    pub(crate) fn validate_invocation(&self, args: CallbackArgs) -> Result<(), String> {
        if !self.enabled {
            return Err("The control is disabled".into());
        }
        match args.value() {
            None if matches!(self.kind, ControlKind::Button) => Ok(()),
            Some(value) => self.kind.validate_value(&value),
            None => Err("The control requires a value".into()),
        }
    }

    pub(crate) fn accept_value(&mut self, value: ControlValue) {
        self.kind.set_value(value);
    }
}

#[derive(Debug)]
pub struct ControlPanel {
    pub id: String,
    pub title: String,
    pub controls: Vec<Control>,
}

#[derive(Default)]
pub struct ControlPanels {
    pub panels: Vec<ControlPanel>,
    pub visible: bool,
    pub detached_error: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum PanelCommand {
    Add {
        panel: String,
        title: String,
    },
    Rename {
        panel: String,
        title: String,
    },
    Remove {
        panel: String,
    },
    Install {
        panel: String,
        control: Control,
    },
    RemoveControl {
        panel: String,
        control: String,
    },
    SetValue {
        panel: String,
        control: String,
        value: ControlValue,
        revision: u64,
    },
    SetEnabled {
        panel: String,
        control: String,
        enabled: bool,
    },
    SetBinding {
        panel: String,
        control: String,
        binding: Option<MeasurementBinding>,
    },
    SetFormat {
        panel: String,
        control: String,
        format: ReadoutFormat,
    },
    SetIndicatorColors {
        panel: String,
        control: String,
        colors: IndicatorColors,
    },
    Show(bool),
}

#[derive(Debug)]
pub struct CallbackCompletion {
    pub id: CallbackId,
    pub feedback: Result<String, String>,
    pub value: Option<ControlValue>,
}

impl ControlPanels {
    pub(crate) fn panel(&self, id: &str) -> Result<&ControlPanel, String> {
        self.panels
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(|| format!("Unknown control panel: {id}"))
    }

    pub(crate) fn control(&self, panel: &str, id: &str) -> Result<&Control, String> {
        self.panel(panel)?
            .controls
            .iter()
            .find(|c| c.id == id)
            .ok_or_else(|| format!("Unknown control: {panel}/{id}"))
    }

    pub(crate) fn callback(&self, id: CallbackId) -> Option<&Control> {
        self.panels
            .iter()
            .flat_map(|p| &p.controls)
            .find(|c| c.callback == Some(id))
    }

    pub(crate) fn callback_mut(&mut self, id: CallbackId) -> Option<&mut Control> {
        self.panels
            .iter_mut()
            .flat_map(|p| &mut p.controls)
            .find(|c| c.callback == Some(id))
    }

    fn panel_mut(&mut self, id: &str) -> &mut ControlPanel {
        self.panels
            .iter_mut()
            .find(|p| p.id == id)
            .expect("panel command was validated")
    }

    fn control_mut(&mut self, panel: &str, id: &str) -> &mut Control {
        self.panel_mut(panel)
            .controls
            .iter_mut()
            .find(|c| c.id == id)
            .expect("control command was validated")
    }

    /// The worker validates commands against its definitions before admission.
    /// Both copies apply the same commands in FIFO order.
    pub(crate) fn apply(&mut self, command: PanelCommand) -> Vec<CallbackId> {
        match command {
            PanelCommand::Add { panel, title } => {
                if self.panel(&panel).is_err() {
                    self.panels.push(ControlPanel {
                        id: panel,
                        title,
                        controls: vec![],
                    });
                }
            }
            PanelCommand::Rename { panel, title } => self.panel_mut(&panel).title = title,
            PanelCommand::Remove { panel } => {
                let index = self
                    .panels
                    .iter()
                    .position(|p| p.id == panel)
                    .expect("validated panel");
                return self
                    .panels
                    .remove(index)
                    .controls
                    .into_iter()
                    .filter_map(|c| c.callback)
                    .collect();
            }
            PanelCommand::Install { panel, control } => {
                let controls = &mut self.panel_mut(&panel).controls;
                if let Some(previous) = controls.iter_mut().find(|c| c.id == control.id) {
                    return std::mem::replace(previous, control)
                        .callback
                        .into_iter()
                        .collect();
                }
                controls.push(control);
            }
            PanelCommand::RemoveControl { panel, control } => {
                let controls = &mut self.panel_mut(&panel).controls;
                let index = controls
                    .iter()
                    .position(|c| c.id == control)
                    .expect("validated control");
                return controls.remove(index).callback.into_iter().collect();
            }
            PanelCommand::SetValue {
                panel,
                control,
                value,
                revision,
            } => {
                let control = self.control_mut(&panel, &control);
                control.explicit_revision = revision;
                control.accept_value(value);
            }
            PanelCommand::SetEnabled {
                panel,
                control,
                enabled,
            } => self.control_mut(&panel, &control).enabled = enabled,
            PanelCommand::SetBinding {
                panel,
                control,
                binding,
            } => self.control_mut(&panel, &control).binding = binding,
            PanelCommand::SetFormat {
                panel,
                control,
                format,
            } => self.control_mut(&panel, &control).format = format,
            PanelCommand::SetIndicatorColors {
                panel,
                control,
                colors,
            } => {
                let ControlKind::Indicator {
                    colors: current, ..
                } = &mut self.control_mut(&panel, &control).kind
                else {
                    unreachable!("indicator colors were validated");
                };
                *current = colors;
            }
            PanelCommand::Show(open) => self.visible = open,
        }
        Vec::new()
    }

    /// Drain admitted panel commands before applying a completion. Commands
    /// produced by that callback were admitted before the worker sent its result.
    pub fn complete(&mut self, completion: CallbackCompletion) {
        self.detached_error = None;
        if let Some(control) = self.callback_mut(completion.id) {
            if let Some(value) = completion.value {
                control.accept_value(value);
            }
            if let ControlKind::Number { value, draft, .. } = &mut control.kind {
                *draft = *value;
            }
            control.feedback = Some(completion.feedback);
        } else if let Err(error) = completion.feedback {
            self.detached_error = Some(format!("Control callback {} · {error}", completion.id));
        }
    }
}
