(require-builtin steel/time)

;; ============================================================
;; 1. Configuration
;; ============================================================

;; Server and component names.
(define server-address "127.0.0.1:7240")
(define pid-name "loop")
(define ema-name "smooth")

;; Physical signals.
(define heater-key "furnace1/heater_temperature")
(define sample-key "furnace1/sample_temperature")
(define room-key "furnace1/room_temperature")
(define power-key "furnace1/power")

;; Derived signals.
(define smooth-key "processing/smooth/value")
(define setpoint-key "processing/loop/setpoint")
(define output-key "processing/loop/output")
(define p-key "processing/loop/p")
(define i-key "processing/loop/i")
(define d-key "processing/loop/d")

(define measurement-keys
  (list heater-key sample-key room-key power-key
        smooth-key setpoint-key output-key p-key i-key d-key))

(define max-age-ms 5000)
(define pid-parameters '("setpoint" "kp" "ki" "kd"))

;; Controls panel IDs.
(define measurement-panel "measurements")
(define control-panel "controls")
(define experiment-panel "experiment")
(define diagnostics-panel "diagnostics")
(define controls-installed? #f)

;; Demonstration settings for the virtual furnace, not safety limits.
(define heating-setpoint 35.0)
(define target-temperature 30.0)
(define cooling-setpoint 25.0)
(define heating-timeout-ms 300000)
(define holding-time-ms 30000)

;; ============================================================
;; 2. Connection and subscriptions
;; ============================================================

;; Wait for the asynchronous connection to become ready.
;; Only the Steel worker sleeps; Rust continues processing I/O and GUI.
(define (wait-ready! attempts)
  (let ((status (lab/status)))
    (cond
      ((equal? status "Ready") #t)
      ((equal? status "Stopped") #f)
      ((<= attempts 0) #f)
      (else
        (time/sleep-ms 100)
        (wait-ready! (- attempts 1))))))

;; Reuse an existing connection; its remote address is not rechecked.
(define (connect!)
  (let ((status (lab/status)))
    (cond
      ((equal? status "Ready") #t)
      ((equal? status "Connecting") (wait-ready! 100))
      ((equal? status "Stopped")
       (and (lab/connect! server-address)
            (wait-ready! 100)))
      (else #f))))

;; One confirmed subscription for plots, readouts and scenario waits.
(define (subscribe!)
  (lab/subscribe! measurement-keys))

;; ============================================================
;; 3. Association list helpers
;; ============================================================

;; Read a required field from a server response.
(define (field record key)
  (let ((entry (assoc key record)))
    (if entry
        (cadr entry)
        (error (string-append "Missing field: " key)))))

;; Return the first matching record, or #f.
(define (find-record predicate records)
  (cond
    ((null? records) #f)
    ((predicate (car records)) (car records))
    (else (find-record predicate (cdr records)))))

;; ============================================================
;; 4. PID configuration and output authority
;; ============================================================

;; The demo has only two components, both on the first snapshot page.
(define (pid-instance snapshot)
  (let ((instance
          (find-record
            (lambda (item)
              (equal? (field (field item "configuration") "name")
                      pid-name))
            (field snapshot "instances"))))
    (if instance
        instance
        (error "PID controller not found"))))

;; Change state using the current configuration revision.
(define (pid-state! state)
  (let* ((snapshot (lab/components))
         (instance (pid-instance snapshot))
         (current (field instance "state")))
    (if (equal? current state)
        #t
        (lab/controller-state!
          pid-name state (field snapshot "revision")))))

(define (power-output)
  (let ((output
          (find-record
            (lambda (item)
              (equal? (field item "key") power-key))
            (lab/outputs))))
    (if output
        output
        (error "Power output not found"))))

;; These are preliminary checks; server authority remains decisive.
(define (manual-required!)
  (if (null? (field (power-output) "owner"))
      #t
      (error "Power output is owned by a controller")))

(define (auto-authority)
  (let* ((instance (pid-instance (lab/components)))
         (authority (power-output))
         (owner (field authority "owner")))
    (unless (and (equal? (field instance "state") "auto")
                 (equal? owner (list pid-name (field instance "incarnation")))
                 (not (field authority "outcome_unknown")))
      (error "PID does not have confirmed Auto authority"))
    (list owner (field authority "generation"))))

;; Obtain update policies from the server, not from hard-coded PID rules.
(define (parameter-schema type-id)
  (let ((descriptor
          (find-record
            (lambda (item)
              (equal? (field item "type_id") type-id))
            (lab/component-types))))
    (if descriptor (field descriptor "parameters") '())))

(define (live-parameter? schema name)
  (let* ((parameter
           (find-record
             (lambda (item) (equal? (field item "name") name))
             schema))
         (policy (and parameter (assoc "update_policy" parameter))))
    (and policy (equal? (cadr policy) "live"))))

;; ============================================================
;; 5. Plot panes and curves
;; ============================================================

;; Binding and subscription are independent operations.
(define (curve! name unit key pane color)
  (plot/add! name unit)
  (plot/bind! name key)
  (plot/set-pane! name pane)
  (plot/set-color! name color))

(define (setup-plots!)
  (plot/pane-rename! "main" "Temperature")
  (plot/pane-add! "power" "Heater power")
  (plot/pane-add! "pid" "PID terms")
  (plot/pane-add! "room" "Room temperature")

  (curve! "Heater" "degC" heater-key "main" "#E57373")
  (curve! "Sample" "degC" sample-key "main" "#64B5F6")
  (curve! "EMA" "degC" smooth-key "main" "#4DB6AC")
  (curve! "Setpoint" "degC" setpoint-key "main" "#BDBDBD")

  ;; PID output and terms have empty units in the server descriptor.
  (curve! "Power" "%" power-key "power" "#F6B04C")
  (curve! "PID output" "" output-key "power" "#B39DDB")
  (curve! "P" "" p-key "pid" "#E57373")
  (curve! "I" "" i-key "pid" "#64B5F6")
  (curve! "D" "" d-key "pid" "#81C784")

  (curve! "Room" "degC" room-key "room" "#81C784"))

;; ============================================================
;; 6. Live measurement readouts
;; ============================================================

;; Rust updates bound values and units without running Scheme callbacks.
(define (readout! panel id label key precision)
  (ui/readout-add! panel id label "")
  (ui/bind! panel id key max-age-ms)
  (ui/set-format! panel id "fixed" precision))

(define (setup-readouts!)
  (ui/panel-add! measurement-panel "Measurements")
  (readout! measurement-panel "heater" "Heater temperature" heater-key 2)
  (readout! measurement-panel "sample" "Sample temperature" sample-key 2)
  (readout! measurement-panel "smooth" "Filtered temperature" smooth-key 2)
  (readout! measurement-panel "room" "Room temperature" room-key 2)
  (readout! measurement-panel "setpoint" "Setpoint" setpoint-key 2)
  (readout! measurement-panel "power" "Heater power" power-key 1))

;; ============================================================
;; 7. Control panel synchronization
;; ============================================================

(define (message! text)
  (ui/set-value! control-panel "status" text))

(define (enable! id enabled)
  (ui/set-enabled! control-panel id enabled))

(define (value! id value)
  (ui/set-value! control-panel id value))

;; Disable editing until a fresh explicit refresh succeeds.
;; Leave Refresh and Power off available; locking is not a hardware stop.
(define (lock-controls!)
  (enable! "auto" #f)
  (enable! "power" #f)
  (enable! "shadow" #f)
  (for-each (lambda (name) (enable! name #f)) pid-parameters)
  (message! "Refresh required"))

;; Read actual settings and authority. The separate snapshots are not atomic.
;; After an acknowledged write, the polled power cache can still be older.
(define (refresh-controls! confirmed-power)
  (lock-controls!)
  (let* ((snapshot (lab/components))
         (instance (pid-instance snapshot))
         (configuration (field instance "configuration"))
         (parameters (field configuration "parameters"))
         (state (field instance "state"))
         (authority (power-output))
         (owner (field authority "owner"))
         (unknown (field authority "outcome_unknown"))
         (auto (equal? state "auto"))
         (manual (null? owner))
         (schema (if auto
                     (parameter-schema (field configuration "type_id"))
                     '()))
         (actual-power (if confirmed-power confirmed-power (lab/get power-key))))

    ;; Programmatic value updates do not invoke the callbacks.
    (value! "auto" auto)
    (value! "auto-lamp" auto)
    (for-each
      (lambda (name) (value! name (field parameters name)))
      pid-parameters)
    (when (number? actual-power)
      (value! "power" actual-power))

    ;; Manual power requires a free output; live parameters remain editable.
    (enable! "power" (and manual (not auto) (number? actual-power)))
    (for-each
      (lambda (name)
        (enable! name (or (not auto) (live-parameter? schema name))))
      pid-parameters)

    ;; Release Auto or enter it from Shadow with known output state.
    (enable! "auto" (or auto
                         (and manual (equal? state "shadow") (not unknown))))
    (enable! "shadow" (and manual
                            (or (equal? state "stopped")
                                (equal? state "fault"))))
    (message! (if unknown
                  "Output outcome unknown"
                  (string-append "PID: " state)))))

(define (refresh!)
  (refresh-controls! #f))

;; ============================================================
;; 8. Operator commands
;; ============================================================

;; Disabling Auto cancels a waiting/scheduled experiment first.
(define (auto! enabled)
  (unless enabled (scenario/cancel!))
  (lock-controls!)
  (if enabled
      (begin (manual-required!) (pid-state! "auto"))
      (pid-state! "shadow"))
  (refresh!))

;; Arduino expects an Integer percentage; Controls supplies a Float.
(define (manual-power! value)
  (let ((percent (inexact->exact (round value))))
    (lock-controls!)
    (manual-required!)
    (lab/set! power-key percent)
    (refresh-controls! percent)))

;; Server validates update policy and applies a single parameter change.
(define (pid-parameter! parameter value)
  (lock-controls!)
  (lab/parameter-set! pid-name parameter value)
  (refresh!))

(define (restart-shadow!)
  (lock-controls!)
  (manual-required!)
  (pid-state! "shadow")
  (refresh!))

;; Cooperative cancellation, release authority, then explicitly write zero.
;; This is not an atomic operation or a hardware emergency stop.
(define (power-off!)
  (scenario/cancel!)
  (lock-controls!)
  (let* ((snapshot (lab/components))
         (instance (pid-instance snapshot)))
    (when (equal? (field instance "state") "auto")
      (lab/controller-state! pid-name "shadow" (field snapshot "revision"))))
  (manual-required!)
  (lab/set! power-key 0)
  (refresh-controls! 0))

;; ============================================================
;; 9. Create operator controls
;; ============================================================

;; The closure captures the name of the parameter being edited.
(define (pid-field! name label minimum maximum step)
  (ui/number-add! control-panel name label 0.0 minimum maximum step
    (lambda (value) (pid-parameter! name value))))

(define (setup-controls!)
  (ui/panel-add! control-panel "Furnace control")
  (ui/toggle-add! control-panel "auto" "Auto mode" #f auto!)

  ;; Manual lamp: last explicitly confirmed controller state, not live data.
  (ui/indicator-add! control-panel "auto-lamp" "Last confirmed PID Auto" #f)
  (ui/set-indicator-colors! control-panel "auto-lamp" "#4CAF50" "#606060")

  (ui/number-add! control-panel "power" "Manual power, %" 0 0 100 1
    manual-power!)

  ;; Editor ranges are not equipment safety limits.
  (pid-field! "setpoint" "Setpoint, degC" -100 1500 1)
  (pid-field! "kp" "Kp" 0 1000 0.1)
  (pid-field! "ki" "Ki" 0 1000 0.01)
  (pid-field! "kd" "Kd" 0 1000 0.01)

  (ui/button-add! control-panel "refresh" "Refresh from server" refresh!)
  (ui/button-add! control-panel "shadow" "Restart Shadow" restart-shadow!)
  (ui/button-add! control-panel "off" "Power off" power-off!)
  (ui/readout-add! control-panel "status" "Status" "Initializing")
  (lock-controls!))

;; ============================================================
;; 10. Cooperative thermal experiment
;; ============================================================

;; Auto must be enabled explicitly before starting.
;; Failure/cancellation preserves already acknowledged commands.
;; Holding means elapsed time after threshold crossing, not a temperature band.
(define (experiment!)
  (let ((authority (auto-authority)))
    (pid-parameter! "setpoint" heating-setpoint)
    (let ((reached-temperature
            (scenario/wait-until! sample-key
              (lambda (temperature) (>= temperature target-temperature))
              max-age-ms heating-timeout-ms)))
      (scenario/sleep! holding-time-ms)
      ;; This detects authority changes on the same server. Timer waits do not
      ;; track the client connection. Cancel before disconnecting or switching servers.
      (unless (equal? authority (auto-authority))
        (error "PID output authority changed during the experiment"))
      (pid-parameter! "setpoint" cooling-setpoint)
      (list (list "result" "completed")
            (list "reached-temperature" reached-temperature)
            (list "holding-time-ms" holding-time-ms)))))

;; Schedule the procedure, rather than calling it directly.
(define (start-experiment!)
  (auto-authority)
  (scenario/start! experiment!))

(define (setup-experiment!)
  (ui/panel-add! experiment-panel "Thermal experiment")
  (ui/readout-add! experiment-panel "description" "Program"
    (string-append "Setpoint " (to-string heating-setpoint)
                   " C; wait for " (to-string target-temperature)
                   " C; hold " (to-string holding-time-ms)
                   " ms; setpoint " (to-string cooling-setpoint) " C"))
  (ui/button-add! experiment-panel "start" "Start experiment" start-experiment!))

;; ============================================================
;; 11. Diagnostics and configuration save
;; ============================================================

;; Explicit diagnostic query; the full snapshot is also returned to the caller.
(define (diagnostics!)
  (ui/set-value! diagnostics-panel "status" "Refresh required")
  (lab/ping)
  (let* ((snapshot (lab/server-status))
         (server (field snapshot "server"))
         (recorder (field snapshot "recorder")))
    (ui/set-value! diagnostics-panel "status"
      (string-append "Server: " (field server "state")
                     "; clients: " (to-string (field server "active_clients"))
                     "; recorder: " (field recorder "state")))
    snapshot))

;; Save only on explicit request. Inline configurations have no external file.
;; A missing reply does not justify retrying the mutation.
(define (save-experiment!)
  (ui/set-value! diagnostics-panel "save-status" "Save not confirmed")
  (let ((saved (lab/save!)))
    (ui/set-value! diagnostics-panel "save-status"
      (string-append "Saved revision: " (to-string (field saved "revision"))))
    saved))

(define (setup-diagnostics!)
  (ui/panel-add! diagnostics-panel "Server diagnostics")
  (ui/readout-add! diagnostics-panel "status" "Last status" "Not requested")
  (ui/button-add! diagnostics-panel "refresh" "Read server status" diagnostics!)
  (ui/readout-add! diagnostics-panel "save-status" "Configuration" "Not saved")
  (ui/button-add! diagnostics-panel "save" "Save configuration" save-experiment!))

;; ============================================================
;; 12. Entry point
;; ============================================================

;; Loading this file only defines functions. Call initialize! explicitly.
;; Initialization does not activate PID, start a scenario or change power.
(define (initialize!)
  (unless (connect!)
    (error "Cannot connect to lab-server"))
  (lab/ping)
  (setup-plots!)
  ;; Reuse the registered callbacks and last confirmed values on repeated calls.
  (unless controls-installed?
    (setup-readouts!)
    (setup-controls!)
    (setup-experiment!)
    (setup-diagnostics!)
    (set! controls-installed? #t))
  (subscribe!)
  (ui/show!)
  (refresh!))

;; Run from the REPL after loading:
;; (initialize!)
