(require "arduino/config.scm")
(require "arduino/common.scm")
(require "arduino/interface.scm")

(define experiment-panel "experiment")
(define controls-installed? #f)

;; Demonstration settings for the virtual furnace, not safety limits.
(define heating-setpoint 35.0)
(define target-temperature 30.0)
(define cooling-setpoint 25.0)
(define heating-timeout-ms 300000)
(define holding-time-ms 30000)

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
      ;; The connected scenario guards the session. Recheck authority within it.
      (unless (equal? authority (auto-authority))
        (error "PID output authority changed during the experiment"))
      (pid-parameter! "setpoint" cooling-setpoint)
      (list (list "result" "completed")
            (list "reached-temperature" reached-temperature)
            (list "holding-time-ms" holding-time-ms)))))

;; Schedule the procedure on the current Ready session.
(define (start-experiment!)
  (auto-authority)
  (scenario/start-connected! experiment!))

(define (setup-experiment!)
  (ui/panel-add! experiment-panel "Thermal experiment")
  (ui/readout-add! experiment-panel "description" "Program"
    (string-append "Setpoint " (to-string heating-setpoint)
                   " C; wait for " (to-string target-temperature)
                   " C; hold " (to-string holding-time-ms)
                   " ms; setpoint " (to-string cooling-setpoint) " C"))
  (ui/button-add! experiment-panel "start" "Start experiment" start-experiment!))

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
