(require-builtin steel/time)

;; ============================================================
;; Configuration
;; ============================================================

(define server "127.0.0.1:7240")
(define panel "furnace")
(define pid "loop")
(define pid-parameters '("setpoint" "kp" "ki" "kd"))

(define heater "furnace1/heater_temperature")
(define sample "furnace1/sample_temperature")
(define room "furnace1/room_temperature")
(define power "furnace1/power")

(define smooth "processing/smooth/value")
(define setpoint "processing/loop/setpoint")
(define output "processing/loop/output")

;; ============================================================
;; Connection
;; ============================================================

(define (wait-ready! attempts)
  (cond
    ((equal? (lab/status) "Ready") #t)
    ((equal? (lab/status) "Stopped") #f)
    ((<= attempts 0) #f)
    (else
     (time/sleep-ms 100)
     (wait-ready! (- attempts 1)))))

(define (connect!)
  (cond
    ((equal? (lab/status) "Ready") #t)
    ((equal? (lab/status) "Connecting")
     (wait-ready! 100))
    ((equal? (lab/status) "Stopped")
     (and (lab/connect! server)
          (wait-ready! 100)))
    (else #f)))

;; ============================================================
;; Association list helpers
;; ============================================================

(define (field record key)
  (cond
    ((null? record)
     (error (string-append "Missing field: " key)))
    ((equal? (caar record) key)
     (cadar record))
    (else
     (field (cdr record) key))))

(define (find-record predicate records)
  (cond
    ((null? records) #f)
    ((predicate (car records)) (car records))
    (else (find-record predicate (cdr records)))))

;; ============================================================
;; PID configuration and output authority
;; ============================================================

(define (pid-instance snapshot)
  (let ((instance
         (find-record
          (lambda (item)
            (equal?
             (field (field item "configuration") "name")
             pid))
          (field snapshot "instances"))))
    (if instance
        instance
        (error "PID loop not found"))))

(define (parameter-schema type-id)
  (let ((descriptor
         (find-record
          (lambda (item) (equal? (field item "type_id") type-id))
          (lab/component-types))))
    (if descriptor (field descriptor "parameters") '())))

(define (live-parameter? schema name)
  (let* ((parameter
          (find-record
           (lambda (item) (equal? (field item "name") name))
           schema))
         (policy
          (and parameter
               (find-record
                (lambda (entry) (equal? (car entry) "update_policy"))
                parameter))))
    (and policy (equal? (cadr policy) "live"))))

(define (power-output)
  (let ((item
         (find-record
          (lambda (item)
            (equal? (field item "key") power))
          (lab/outputs))))
    (if item
        item
        (error "Power output not found"))))

(define (pid-state! state)
  (let* ((snapshot (lab/components))
         (instance (pid-instance snapshot))
         (current (field instance "state")))
    (if (equal? current state)
        #t
        (lab/controller-state!
         pid
         state
         (field snapshot "revision")))))

(define (manual-required!)
  (if (null? (field (power-output) "owner"))
      #t
      (error "Power output is owned by a controller")))

;; ============================================================
;; Plot panes
;; ============================================================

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

  ;; Temperature
  (curve! "Heater" "degC" heater
          "main"
          "#E57373")

  (curve! "Sample" "degC" sample
          "main"
          "#64B5F6")

  (curve! "EMA" "degC" smooth
          "main"
          "#4DB6AC")

  (curve! "Setpoint" "degC" setpoint
          "main"
          "#BDBDBD")

  ;; Actual power and PID proposal
  (curve! "Power" "%" power
          "power"
          "#F6B04C")

  (curve! "PID output" "" output
          "power"
          "#B39DDB")

  ;; PID terms
  (curve! "P" "" "processing/loop/p"
          "pid"
          "#E57373")

  (curve! "I" "" "processing/loop/i"
          "pid"
          "#64B5F6")

  (curve! "D" "" "processing/loop/d"
          "pid"
          "#81C784")

  ;; Room temperature
  (curve! "Room" "degC" room
          "room"
          "#81C784")

  ;; Subscribe to all signals
  (lab/subscribe!
   (list heater sample room power smooth setpoint output
         "processing/loop/p"
         "processing/loop/i"
         "processing/loop/d")))

;; ============================================================
;; Control panel helpers
;; ============================================================

(define (message! text)
  (ui/set-value! panel "status" text))

(define (enable! control enabled)
  (ui/set-enabled! panel control enabled))

(define (value! control value)
  (ui/set-value! panel control value))

;; Disable editing until server state has been confirmed.
(define (lock-controls!)
  (enable! "auto" #f)
  (enable! "power" #f)
  (enable! "shadow" #f)
  (for-each (lambda (name) (enable! name #f)) pid-parameters)
  (message! "Refresh required"))

;; ============================================================
;; Read actual server configuration
;; ============================================================

(define (refresh!)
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
         (actual-power (lab/get power)))

    (value! "auto" auto)
    (for-each
     (lambda (name)
       (value! name (field parameters name)))
     pid-parameters)

    (if (number? actual-power)
        (value! "power" actual-power)
        #f)

    (enable! "power"
             (and manual (not auto)
                  (number? actual-power)))

    (for-each
     (lambda (name)
       (enable! name (or (not auto) (live-parameter? schema name))))
     pid-parameters)

    ;; Auto can always be released.
    ;; Entering Auto requires Shadow and known output state.
    (enable! "auto"
             (or auto
                 (and manual
                      (equal? state "shadow")
                      (not unknown))))

    (enable! "shadow"
             (and manual
                  (or (equal? state "stopped")
                      (equal? state "fault"))))

    (message!
     (if unknown
         "Output outcome unknown"
         (string-append "PID: " state)))))

;; ============================================================
;; Operator commands
;; ============================================================

(define (auto! enabled)
  (lock-controls!)

  (if enabled
      (begin
        (manual-required!)
        (pid-state! "auto"))
      (pid-state! "shadow"))

  (refresh!))

(define (manual-power! value)
  (let ((percent (inexact->exact (round value))))
    (lock-controls!)
    (manual-required!)
    (lab/set! power percent)
    (refresh!)
    (value! "power" percent)
    (message! "Power command acknowledged")))

(define (pid-parameter! parameter value)
  (lock-controls!)
  (lab/parameter-set! pid parameter value)
  (refresh!))

(define (restart-shadow!)
  (lock-controls!)
  (manual-required!)
  (pid-state! "shadow")
  (refresh!))

(define (power-off!)
  (lock-controls!)

  ;; Release PID authority before writing manual power.
  (let* ((snapshot (lab/components))
         (instance (pid-instance snapshot)))
    (if (equal? (field instance "state") "auto")
        (lab/controller-state!
         pid
         "shadow"
         (field snapshot "revision"))
        #t))

  (manual-required!)
  (lab/set! power 0)

  (refresh!)
  (value! "power" 0)
  (message! "Zero power command acknowledged"))

;; ============================================================
;; Create controls
;; ============================================================

(define (pid-field! name label minimum maximum step)
  (ui/number-add!
   panel
   name
   label
   0.0
   minimum
   maximum
   step
   (lambda (value)
     (pid-parameter! name value))))

(define (setup-controls!)
  (ui/panel-add! panel "Furnace control")

  (ui/toggle-add!
   panel
   "auto"
   "Auto mode"
   #f
   auto!)

  (ui/number-add!
   panel
   "power"
   "Manual power, %"
   0
   0
   100
   1
   manual-power!)

  (pid-field! "setpoint" "Setpoint, degC"
              -100
              1500
              1)

  (pid-field! "kp" "Kp"
              0
              1000
              0.1)

  (pid-field! "ki" "Ki"
              0
              1000
              0.01)

  (pid-field! "kd" "Kd"
              0
              1000
              0.01)

  (ui/button-add!
   panel
   "refresh"
   "Refresh from server"
   refresh!)

  (ui/button-add!
   panel
   "shadow"
   "Restart Shadow"
   restart-shadow!)

  (ui/button-add!
   panel
   "off"
   "Manual / Power off"
   power-off!)

  (ui/readout-add!
   panel
   "status"
   "Status"
   "Initializing")

  (lock-controls!)
  (ui/show!)
  (refresh!))

;; ============================================================
;; Entry point
;; ============================================================

(define (start!)
  (if (connect!)
      (begin
        (setup-plots!)
        (setup-controls!))
      (error "Connection did not become Ready")))

(start!)
