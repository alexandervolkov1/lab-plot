(require-builtin steel/time)

;; Connection
(define server-address "127.0.0.1:7240")

;; Device signals
(define heater-key "furnace1/heater_temperature")
(define sample-key "furnace1/sample_temperature")
(define room-key "furnace1/room_temperature")
(define power-key "furnace1/power")

;; Processing components
(define pid-name "loop")
(define ema-name "smooth")

;; Derived signals
(define smooth-key "processing/smooth/value")
(define setpoint-key "processing/loop/setpoint")
(define output-key "processing/loop/output")

;; Measurement freshness
(define max-age-ms 5000)

;; Connection
