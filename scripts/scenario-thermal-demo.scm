;; Start lab-server with examples/virtual-plant.toml. Connect and put the
;; virtual loop in Auto explicitly before pressing Start.
(define thermal-sample "furnace1/sample_temperature")
(define thermal-power "furnace1/power")

(define (thermal-experiment!)
  (lab/parameter-set! "loop" "setpoint" 35.0)
  (let ((reading
          (call-with-exception-handler
            (lambda (problem) (list #f (to-string problem)))
            (lambda ()
              (list #t
                    (scenario/wait-until! thermal-sample
                      (lambda (temperature) (>= temperature 22.0))
                      5000 120000))))))
    (if (car reading)
        (begin
          (scenario/sleep! 5000)
          (lab/parameter-set! "loop" "setpoint" 25.0)
          (list "temperature reached" (cadr reading)))
        (list "temperature wait failed" (cadr reading)))))

(define (thermal-start!)
  (lab/subscribe! (list thermal-sample thermal-power))
  (scenario/start-connected! thermal-experiment!))

(plot/add! "Virtual sample" "degC")
(plot/bind! "Virtual sample" thermal-sample)
(ui/panel-add! "thermal-scenario" "Virtual thermal scenario")
(ui/button-add! "thermal-scenario" "start" "Start" thermal-start!)
(ui/readout-add! "thermal-scenario" "sample" "Sample temperature" "")
(ui/bind! "thermal-scenario" "sample" thermal-sample 5000)
(ui/set-format! "thermal-scenario" "sample" "fixed" 2)
(ui/readout-add! "thermal-scenario" "power" "Power" "")
(ui/bind! "thermal-scenario" "power" thermal-power 5000)
(ui/set-format! "thermal-scenario" "power" "fixed" 1)
(ui/show!)
