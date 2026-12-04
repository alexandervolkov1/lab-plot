(require "../../scripts/arduino/config.scm")
(require "../../scripts/arduino/common.scm")
(require "../../scripts/arduino/model.scm")
(require "../../scripts/arduino/interface.scm")

;; Requires the lab-server Arduino driver and Designer firmware commands.
;; Loading the script applies the Designer settings before subscribing.

(define server server-address)
(define heater heater-key)
(define sample sample-key)
(define room room-key)
(define power power-key)

(define status lab/status)
(define get lab/get)
(define set lab/set!)
(define curve! bind-curve!)

(define (power! value)
  (set power value))

(define (configure-model!)
  (stage-model! 12345 0.03 0.03 0.2 0.1)
  (apply-model!))

;; Initialize plots and subscriptions
(define (start!)
  (if (connect!)
      (begin
        (configure-model!)
        (curve! "Heater" "degC" heater)
        (curve! "Sample" "degC" sample)
        (curve! "Room" "degC" room)
        (curve! "Power" "%" power)
        (sub-all!))
      (error "Connection to lab-server did not become Ready")))

(start!)
