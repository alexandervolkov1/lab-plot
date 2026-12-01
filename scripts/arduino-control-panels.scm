;; Load after arduino-start.scm and, optionally, arduino-plot-panes.scm.
;; Registration only configures the UI. Server operations run on user input.
(define (make-heater-panel! panel-id power-key)
  (ui/panel-add! panel-id "Heater control")
  (ui/readout-add! panel-id "status" "Last action" "Ready")
  (let ((write-power!
         (lambda (value)
           (lab/set! power-key value)
           (ui/set-value! panel-id "status" "Power request acknowledged"))))
    (ui/number-add! panel-id "power" "Requested power, %" 0 0 100 1
      (lambda (value)
        ;; The UI passes Float. The Arduino power parameter requires Integer.
        (let ((percent (inexact->exact (round value))))
          (write-power! percent)
          (ui/set-value! panel-id "power" percent))))
    (ui/toggle-add! panel-id "enabled" "Heating enabled" #false
      (lambda (enabled)
        (let ((percent (if enabled 30 0)))
          (write-power! percent)
          (ui/set-value! panel-id "power" percent)
          (ui/set-enabled! panel-id "power" enabled))))
    (ui/button-add! panel-id "zero" "Set power to zero"
      (lambda ()
        (write-power! 0)
        (ui/set-value! panel-id "power" 0)
        (ui/set-value! panel-id "enabled" #false)
        (ui/set-enabled! panel-id "power" #false))))
  (ui/button-add! panel-id "read" "Read server power"
    (lambda ()
      (let ((value (lab/get power-key)))
        (if (null? value)
            (ui/set-value! panel-id "status" "No power reading available")
            (ui/set-value! panel-id "status"
              (string-append "Server reading: " (number->string value) " %"))))))
  (ui/set-enabled! panel-id "power" #false))

(make-heater-panel! "heater" "furnace1/power")
(ui/show!)
