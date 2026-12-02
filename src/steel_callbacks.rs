use std::{cell::RefCell, collections::HashMap, rc::Rc};

use steel::{RootedSteelVal, SteelVal, rvals::Result as SteelResult, steel_vm::engine::Engine};

use crate::{
    control_panels::{
        CallbackArgs, CallbackId, Control, ControlKind, ControlPanels, ControlValue, PanelCommand,
    },
    integration::ControlSender,
};

type ProcedurePredicate = fn(&[SteelVal]) -> SteelResult<SteelVal>;

#[derive(Default)]
struct Registry {
    model: ControlPanels,
    callbacks: HashMap<CallbackId, Rc<RootedSteelVal>>,
    next_id: u64,
}

thread_local! {
    static REGISTRY: RefCell<Option<Registry>> = const { RefCell::new(None) };
}

pub struct SteelCallbacks {
    zero: RootedSteelVal,
    one: RootedSteelVal,
}

impl SteelCallbacks {
    pub fn new(engine: &mut Engine) -> Self {
        fn dispatcher(engine: &mut Engine, source: &'static str) -> RootedSteelVal {
            engine
                .compile_and_run_raw_program(source)
                .expect("valid callback dispatcher")
                .pop()
                .expect("dispatcher value")
                .as_rooted()
        }
        let zero = dispatcher(engine, "(lambda (callback) (callback))");
        let one = dispatcher(engine, "(lambda (callback value) (callback value))");
        REGISTRY.with(|slot| {
            assert!(slot.borrow().is_none());
            *slot.borrow_mut() = Some(Registry::default());
        });
        Self { zero, one }
    }

    pub fn invoke(
        &self,
        engine: &mut Engine,
        id: CallbackId,
        args: CallbackArgs,
    ) -> Result<(SteelVal, Option<ControlValue>), String> {
        let (root, revision) = with_registry(|registry| {
            let control = registry
                .model
                .callback(id)
                .ok_or("Unknown or replaced control callback")?;
            control.validate_invocation(args)?;
            Ok((registry.callbacks[&id].clone(), control.explicit_revision))
        })?;
        let (dispatch, value) = match args {
            CallbackArgs::None => (&self.zero, None),
            CallbackArgs::Number(n) => (&self.one, Some(SteelVal::NumV(n))),
            CallbackArgs::Boolean(b) => (&self.one, Some(SteelVal::BoolV(b))),
        };
        let arguments = std::iter::once(root.value().clone()).chain(value).collect();
        let result = engine
            .call_function_with_args(dispatch.value().clone(), arguments)
            .map_err(|error| error.to_string())?;
        let committed = with_registry(|registry| {
            if let Some(control) = registry.model.callback_mut(id)
                && control.explicit_revision == revision
                && let Some(value) = args.value()
            {
                control.accept_value(value.clone());
                return Ok(Some(value));
            }
            Ok(None)
        })?;
        Ok((result, committed))
    }
}

impl Drop for SteelCallbacks {
    fn drop(&mut self) {
        // Release all root tokens on this thread while the Engine is still alive.
        REGISTRY.with(|slot| drop(slot.take()));
    }
}

fn with_registry<T>(f: impl FnOnce(&mut Registry) -> Result<T, String>) -> Result<T, String> {
    REGISTRY.with(|slot| {
        f(slot
            .borrow_mut()
            .as_mut()
            .ok_or("Control registry is unavailable")?)
    })
}

pub(crate) fn procedure_predicate(engine: &Engine) -> ProcedurePredicate {
    let SteelVal::FuncV(predicate) = engine
        .extract_value("procedure?")
        .expect("Steel procedure?")
    else {
        unreachable!("Steel procedure? is a native function pointer")
    };
    predicate
}

pub(crate) fn send(
    sender: &ControlSender,
    make: impl FnOnce(&ControlPanels) -> Result<PanelCommand, String>,
) -> Result<bool, String> {
    let retired = with_registry(|registry| {
        let command = make(&registry.model)?;
        registry.commit(sender, command, None)
    })?;
    drop(retired);
    Ok(true)
}

pub(crate) fn install(
    sender: &ControlSender,
    panel: String,
    id: String,
    label: String,
    kind: ControlKind,
    procedure: Option<(ProcedurePredicate, SteelVal)>,
) -> Result<bool, String> {
    let retired = with_registry(|registry| {
        registry.model.panel(&panel)?;
        let new = if let Some((predicate, procedure)) = procedure {
            if !matches!(
                predicate(std::slice::from_ref(&procedure)).map_err(|e| e.to_string())?,
                SteelVal::BoolV(true)
            ) {
                return Err("Control callback must be a procedure".into());
            }
            let id = CallbackId(registry.next_id);
            registry.next_id = registry
                .next_id
                .checked_add(1)
                .ok_or("Callback IDs exhausted")?;
            Some((id, Rc::new(procedure.as_rooted())))
        } else {
            None
        };
        let control = Control::new(id, label, kind, new.as_ref().map(|(id, _)| *id));
        registry.commit(sender, PanelCommand::Install { panel, control }, new)
    })?;
    drop(retired);
    Ok(true)
}

pub(crate) fn panels<T>(f: impl FnOnce(&ControlPanels) -> T) -> Result<T, String> {
    with_registry(|registry| Ok(f(&registry.model)))
}

impl Registry {
    fn commit(
        &mut self,
        sender: &ControlSender,
        command: PanelCommand,
        new: Option<(CallbackId, Rc<RootedSteelVal>)>,
    ) -> Result<Vec<Rc<RootedSteelVal>>, String> {
        sender.control_panel(command.clone())?;
        let retired = self
            .model
            .apply(command)
            .into_iter()
            .filter_map(|id| self.callbacks.remove(&id))
            .collect();
        self.callbacks.extend(new);
        Ok(retired)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        integration::{CONTROL_CAPACITY, Integration},
        plots::{PlotCommand, PlotState},
        steel_api::register_ui_functions,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use steel::{rvals::Custom, steel_vm::register_fn::RegisterFn};

    struct Fixture {
        callbacks: SteelCallbacks,
        engine: Engine,
        bridge: Integration,
        plots: PlotState,
    }

    impl Fixture {
        fn new() -> Self {
            let bridge = Integration::default();
            let mut engine = Engine::new();
            let callbacks = SteelCallbacks::new(&mut engine);
            register_ui_functions(&mut engine, bridge.sender());
            Self {
                callbacks,
                engine,
                bridge,
                plots: PlotState::default(),
            }
        }

        fn eval(&mut self, source: &'static str) -> SteelResult<SteelVal> {
            self.engine
                .compile_and_run_raw_program(source)
                .map(|mut values| values.pop().unwrap())
        }

        fn update(&mut self) {
            self.bridge.update(&mut self.plots);
        }

        fn id(&self, panel: &str, control: &str) -> CallbackId {
            self.bridge
                .controls
                .control(panel, control)
                .unwrap()
                .callback
                .unwrap()
        }

        fn invoke(
            &mut self,
            id: CallbackId,
            args: CallbackArgs,
        ) -> Result<(SteelVal, Option<ControlValue>), String> {
            self.callbacks.invoke(&mut self.engine, id, args)
        }
    }

    #[test]
    fn live_controls_validate_and_commit_settings_in_fifo_order() {
        let mut f = Fixture::new();
        f.eval(
            r##"
            (ui/panel-add! "p" "Panel")
            (ui/indicator-add! "p" "lamp" "Lamp" #f)
            (ui/readout-add! "p" "text" "Text" "manual")
            (ui/button-add! "p" "button" "Button" (lambda () 0))
            (ui/number-add! "p" "number" "Number" 1 0 2 1 (lambda (x) x))
            (ui/toggle-add! "p" "toggle" "Toggle" #f (lambda (x) x))
            (ui/set-indicator-colors! "p" "lamp" "#ff0000" "#606060")
            (ui/bind! "p" "lamp" "first" 1)
            (ui/bind! "p" "lamp" "second" 18446744073709551615)
            (ui/set-value! "p" "lamp" #t)
            (ui/bind! "p" "text" "number" 5000)
            (ui/set-value! "p" "text" "new manual")
            (ui/set-format! "p" "text" "engineering" 15)
        "##,
        )
        .unwrap();
        f.update();
        let lamp = f.bridge.controls.control("p", "lamp").unwrap();
        assert!(lamp.callback.is_none());
        assert!(
            matches!(lamp.kind, ControlKind::Indicator { value: true, colors } if
            colors.when_true == [255, 0, 0] && colors.when_false == [96; 3])
        );
        assert_eq!(lamp.binding.as_ref().unwrap().key, "second");
        assert_eq!(
            lamp.binding.as_ref().unwrap().max_age.as_millis(),
            u64::MAX as u128
        );
        for invalid in [
            r#"(ui/indicator-add! "p" "lamp" "Lamp" 1)"#,
            r#"(ui/set-value! "p" "lamp" 0)"#,
            r#"(ui/bind! "p" "lamp" "" 1)"#,
            r#"(ui/bind! "p" "lamp" "second" 0)"#,
            r#"(ui/bind! "p" "lamp" "second" -1)"#,
            r#"(ui/bind! "p" "lamp" "second" 1.0)"#,
            r#"(ui/bind! "p" "lamp" "second" 18446744073709551616)"#,
            r#"(ui/bind! "p" "button" "key" 1)"#,
            r#"(ui/bind! "p" "number" "key" 1)"#,
            r#"(ui/bind! "p" "toggle" "key" 1)"#,
            r#"(ui/unbind! "p" "button")"#,
            r#"(ui/set-format! "p" "lamp" "fixed" 1)"#,
            r#"(ui/set-format! "p" "text" "custom" 0)"#,
            r#"(ui/set-format! "p" "text" "auto" 16)"#,
            r#"(ui/set-format! "p" "text" "fixed" 1.0)"#,
            r##"(ui/set-indicator-colors! "p" "lamp" "#ff0000" "#xyz000")"##,
            r##"(ui/set-indicator-colors! "p" "text" "#ff0000" "#606060")"##,
        ] {
            assert!(f.eval(invalid).is_err(), "{invalid}");
        }

        for _ in 0..CONTROL_CAPACITY {
            f.eval("(ui/show!)").unwrap();
        }
        assert!(f.eval(r#"(ui/unbind! "p" "lamp")"#).is_err());
        assert!(
            f.eval(r#"(ui/indicator-add! "p" "lamp" "Replacement" #f)"#)
                .is_err()
        );
        panels(|model| {
            assert_eq!(
                model
                    .control("p", "lamp")
                    .unwrap()
                    .binding
                    .as_ref()
                    .unwrap()
                    .key,
                "second"
            );
        })
        .unwrap();
        f.update();
        f.eval(r#"(ui/unbind! "p" "text")"#).unwrap();
        f.eval(r#"(ui/indicator-add! "p" "lamp" "Replacement" #f)"#)
            .unwrap();
        f.update();
        let text = f.bridge.controls.control("p", "text").unwrap();
        assert!(text.binding.is_none());
        assert_eq!(
            text.format,
            crate::control_panels::ReadoutFormat::Engineering(15)
        );
        assert!(matches!(&text.kind, ControlKind::Readout(value) if value == "new manual"));
        let lamp = &f.bridge.controls.panels[0].controls[0];
        assert_eq!(lamp.label, "Replacement");
        assert!(lamp.binding.is_none());
        assert!(
            matches!(lamp.kind, ControlKind::Indicator { value: false, colors } if
            colors == crate::control_panels::IndicatorColors::default())
        );
        f.eval(
            r#"
            (ui/bind! "p" "lamp" "key" 1)
            (ui/control-remove! "p" "lamp")
            (ui/bind! "p" "text" "key" 1)
            (ui/panel-remove! "p")
        "#,
        )
        .unwrap();
        f.update();
        assert!(f.bridge.controls.panels.is_empty());
    }

    #[test]
    fn ordered_ui_definitions_validation_and_programmatic_values() {
        let mut f = Fixture::new();
        f.eval(
            r#"
            (ui/panel-add! "z" "First")
            (ui/panel-add! "a" "Second")
            (ui/button-add! "z" "one" "First button" (lambda () (error! "must not run")))
            (ui/number-add! "z" "two" "Number" 1 0 10 0.5 (lambda (x) (error! "must not run")))
            (ui/toggle-add! "z" "three" "Switch" #f (lambda (x) (error! "must not run")))
            (ui/readout-add! "z" "four" "Text" "")
            (ui/panel-add! "z" "Ignored")
            (define after-duplicate (ui/panels))
            (ui/panel-rename! "z" "Renamed")
            (ui/set-value! "z" "two" 3)
            (ui/set-value! "z" "three" #t)
            (ui/set-value! "z" "four" "ready")
            (ui/set-enabled! "z" "two" #f)
            (ui/show!)
        "#,
        )
        .unwrap();
        assert_eq!(
            f.eval(r#"(equal? after-duplicate '((("id" "z") ("title" "First")) (("id" "a") ("title" "Second"))))"#).unwrap(),
            SteelVal::BoolV(true)
        );
        assert_eq!(
            f.eval(r#"(equal? (ui/panels) '((("id" "z") ("title" "Renamed")) (("id" "a") ("title" "Second"))))"#).unwrap(),
            SteelVal::BoolV(true)
        );
        assert!(f.bridge.controls.panels.is_empty());
        f.update();
        assert!(f.bridge.controls.visible);
        let panel = &f.bridge.controls.panels[0];
        let ids: Vec<_> = panel.controls.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(ids, ["one", "two", "three", "four"]);
        assert!(matches!(
            panel.controls[1].kind,
            ControlKind::Number {
                value: 3.0,
                draft: 3.0,
                ..
            }
        ));
        assert!(!panel.controls[1].enabled);
        assert!(matches!(panel.controls[2].kind, ControlKind::Toggle(true)));
        assert!(matches!(&panel.controls[3].kind, ControlKind::Readout(text) if text == "ready"));
        assert!(panel.controls.iter().all(|c| c.feedback.is_none()));

        for (command, diagnostic) in [
            (r#"(ui/panel-add! " " "Title")"#, "Panel ID cannot be empty"),
            (r#"(ui/panel-add! 'p "Title")"#, "steel string"),
            (
                r#"(ui/readout-add! "z" "four" "Text" 'ready)"#,
                "steel string",
            ),
            (r#"(ui/panel-add! "x" "")"#, "Panel title cannot be empty"),
            (r#"(ui/panel-rename! "x" "Title")"#, "Unknown control panel"),
            (
                r#"(ui/button-add! "z" "" "Control" (lambda () 0))"#,
                "Control ID cannot be empty",
            ),
            (
                r#"(ui/button-add! "z" "one" "Control" 5)"#,
                "must be a procedure",
            ),
            (
                r#"(ui/button-add! "missing" "one" "Control" (lambda () 0))"#,
                "Unknown control panel",
            ),
            (
                r#"(ui/number-add! "z" "one" "Number" 0 1 2 1 (lambda (x) x))"#,
                "min <= value",
            ),
            (
                r#"(ui/number-add! "z" "one" "Number" 1 2 0 1 (lambda (x) x))"#,
                "min <= value",
            ),
            (
                r#"(ui/number-add! "z" "one" "Number" 0 0 2 0 (lambda (x) x))"#,
                "positive step",
            ),
            (
                r#"(ui/toggle-add! "z" "one" "Switch" 1 (lambda (x) x))"#,
                "Expected a Boolean",
            ),
            (r#"(ui/set-value! "z" "one" 0)"#, "button has no value"),
            (r#"(ui/set-value! "z" "two" 11)"#, "in [0, 10]"),
            (r#"(ui/set-value! "z" "three" 1)"#, "Value type"),
            (r#"(ui/set-value! "z" "four" #t)"#, "Value type"),
            (r#"(ui/set-enabled! "z" "one" 1)"#, "Expected a Boolean"),
            (r#"(ui/control-remove! "z" "missing")"#, "Unknown control"),
        ] {
            let error = f.eval(command).unwrap_err().to_string();
            assert!(error.contains(diagnostic), "{command}: {error}");
        }

        f.engine.register_fn("infinite-value", || f64::INFINITY);
        assert!(
            f.eval(r#"(ui/set-value! "z" "two" (infinite-value))"#)
                .unwrap_err()
                .to_string()
                .contains("finite")
        );
        assert!(ControlKind::number(0.0, 0.0, f64::INFINITY, 1.0).is_err());
        let old = f.id("z", "one");
        assert!(
            f.invoke(f.id("z", "two"), CallbackArgs::Number(1.0))
                .unwrap_err()
                .contains("disabled")
        );
        f.eval(r#"(ui/button-add! "z" "one" "Replacement" (lambda () 5)) (ui/hide!)"#)
            .unwrap();
        f.update();
        assert!(!f.bridge.controls.visible);
        assert_eq!(f.bridge.controls.panels[0].controls[0].label, "Replacement");
        assert_ne!(old, f.id("z", "one"));
        assert!(f.invoke(old, CallbackArgs::None).is_err());
        let ids = [f.id("z", "one"), f.id("z", "two"), f.id("z", "three")];
        f.eval(r#"(ui/panel-remove! "z")"#).unwrap();
        f.update();
        assert_eq!(f.bridge.controls.panels[0].id, "a");
        assert!(f.bridge.controls.panels[0].controls.is_empty());
        for id in ids {
            assert!(f.invoke(id, CallbackArgs::None).is_err());
        }
        assert!(with_registry(|r| Ok(r.callbacks.is_empty())).unwrap());
    }

    #[test]
    fn closures_capture_state_survive_gc_and_receive_exact_argument_types() {
        let mut f = Fixture::new();
        f.eval(
            r#"
            (define (make-counter)
              (let ((n 0))
                (lambda () (set! n (+ n 1)) n)))
            (define (check-float value) value)
            (ui/panel-add! "p" "Panel")
            (ui/button-add! "p" "a" "A" (make-counter))
            (ui/button-add! "p" "b" "B" (make-counter))
            (ui/number-add! "p" "n" "N" 0 0 5 1 check-float)
            (ui/toggle-add! "p" "b?" "Boolean" #f (lambda (x) x))
        "#,
        )
        .unwrap();
        f.update();
        let a = f.id("p", "a");
        let b = f.id("p", "b");
        assert_eq!(
            f.invoke(a, CallbackArgs::None).unwrap().0,
            SteelVal::IntV(1)
        );
        assert_eq!(
            f.invoke(b, CallbackArgs::None).unwrap().0,
            SteelVal::IntV(1)
        );
        f.eval("(let loop ((n 300000)) (if (= n 0) #t (begin (box n) (loop (- n 1)))))")
            .unwrap();
        assert_eq!(
            f.invoke(a, CallbackArgs::None).unwrap().0,
            SteelVal::IntV(2)
        );
        f.eval("(#%gc-collect)").unwrap();
        assert_eq!(
            f.invoke(b, CallbackArgs::None).unwrap().0,
            SteelVal::IntV(2)
        );
        assert_eq!(
            f.invoke(a, CallbackArgs::None).unwrap().0,
            SteelVal::IntV(3)
        );
        assert!(matches!(
            f.invoke(f.id("p", "n"), CallbackArgs::Number(4.0)).unwrap(),
            (SteelVal::NumV(4.0), Some(ControlValue::Number(4.0)))
        ));
        assert!(matches!(
            f.invoke(f.id("p", "b?"), CallbackArgs::Boolean(true))
                .unwrap(),
            (SteelVal::BoolV(true), Some(ControlValue::Boolean(true)))
        ));
    }

    struct Probe(Arc<AtomicUsize>);
    impl Custom for Probe {}
    impl Drop for Probe {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn failed_admission_keeps_old_roots_and_successful_replacement_and_removal_release_them() {
        let mut f = Fixture::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let probe = drops.clone();
        f.engine.register_fn("probe", move || Probe(probe.clone()));
        let install = r#"(let ((value (probe))) (ui/button-add! "p" "b" "New" (lambda () value)))"#;
        f.eval(r#"(ui/panel-add! "p" "Panel")"#).unwrap();
        f.eval(install).unwrap();
        f.update();
        let old = f.id("p", "b");
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        let sender = f.bridge.sender();
        for _ in 0..CONTROL_CAPACITY {
            sender
                .plot(PlotCommand::Clear {
                    name: "unused".into(),
                })
                .unwrap();
        }
        for command in [
            install,
            r#"(ui/control-remove! "p" "b")"#,
            r#"(ui/panel-remove! "p")"#,
            r#"(ui/set-enabled! "p" "b" #f)"#,
        ] {
            assert!(
                f.eval(command)
                    .unwrap_err()
                    .to_string()
                    .contains("queue is full")
            );
        }
        f.eval("(#%gc-collect)").unwrap();
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert!(matches!(
            f.invoke(old, CallbackArgs::None).unwrap().0,
            SteelVal::Custom(_)
        ));
        f.update();
        assert_eq!(f.id("p", "b"), old);
        f.eval(install).unwrap();
        f.update();
        let replacement = f.id("p", "b");
        assert_ne!(replacement, old);
        assert_eq!(drops.load(Ordering::Relaxed), 2);
        assert!(f.invoke(old, CallbackArgs::None).is_err());
        f.eval(r#"(ui/control-remove! "p" "b")"#).unwrap();
        f.update();
        assert_eq!(drops.load(Ordering::Relaxed), 3);
        assert!(f.invoke(replacement, CallbackArgs::None).is_err());
    }

    #[test]
    fn dispatch_recovers_from_errors_and_allows_self_replacement_and_removal() {
        let mut f = Fixture::new();
        f.eval(
            r#"
            (ui/panel-add! "p" "Panel")
            (ui/button-add! "p" "arity" "Wrong arity" (lambda (x) x))
            (ui/button-add! "p" "error" "Error" (lambda () (error! "body failed")))
            (ui/button-add! "p" "builtin" "GC" #%gc-collect)
            (struct Callable (proc) #:prop:procedure 0)
            (ui/button-add! "p" "struct" "Callable" (Callable (lambda () 42)))
            (let ((cell (box 20)))
              (ui/number-add! "p" "self" "Self" 1 0 100 1
                (lambda (x)
                  (ui/control-remove! "p" "self")
                  (ui/number-add! "p" "self" "Replacement" 30 0 100 1 (lambda (x) x))
                  (#%gc-collect)
                  (+ x (unbox cell)))))
        "#,
        )
        .unwrap();
        f.update();
        assert!(
            f.invoke(f.id("p", "arity"), CallbackArgs::None)
                .unwrap_err()
                .contains("expected 1")
        );
        assert!(
            f.invoke(f.id("p", "error"), CallbackArgs::None)
                .unwrap_err()
                .contains("body failed")
        );
        assert_eq!(
            f.invoke(f.id("p", "builtin"), CallbackArgs::None)
                .unwrap()
                .0,
            SteelVal::Void
        );
        assert_eq!(
            f.invoke(f.id("p", "struct"), CallbackArgs::None).unwrap().0,
            SteelVal::IntV(42)
        );
        let old = f.id("p", "self");
        let (result, value) = f.invoke(old, CallbackArgs::Number(2.0)).unwrap();
        assert_eq!(result, SteelVal::NumV(22.0));
        assert_eq!(value, None);
        f.update();
        let new = f.id("p", "self");
        assert_ne!(old, new);
        f.bridge
            .controls
            .complete(crate::control_panels::CallbackCompletion {
                id: old,
                feedback: Ok("old".into()),
                value: Some(ControlValue::Number(2.0)),
            });
        let item = f.bridge.controls.control("p", "self").unwrap();
        assert!(matches!(item.kind, ControlKind::Number { value: 30.0, .. }));
        assert!(item.feedback.is_none());
        assert_eq!(
            f.invoke(new, CallbackArgs::Number(4.0)).unwrap().0,
            SteelVal::NumV(4.0)
        );
        assert_eq!(f.eval("(+ 20 22)").unwrap(), SteelVal::IntV(42));
    }

    #[test]
    fn an_explicit_callback_write_even_to_the_old_value_has_priority() {
        let mut f = Fixture::new();
        f.eval(
            r#"
            (ui/panel-add! "p" "Panel")
            (ui/number-add! "p" "n" "Number" 1 0 10 1
              (lambda (value) (ui/set-value! "p" "n" 1) value))
        "#,
        )
        .unwrap();
        f.update();
        let (result, value) = f.invoke(f.id("p", "n"), CallbackArgs::Number(5.0)).unwrap();
        assert_eq!(result, SteelVal::NumV(5.0));
        assert_eq!(value, None);
        f.update();
        assert!(matches!(
            f.bridge.controls.control("p", "n").unwrap().kind,
            ControlKind::Number { value: 1.0, .. }
        ));
    }
}
