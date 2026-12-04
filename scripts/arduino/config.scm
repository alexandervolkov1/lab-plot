;; Defaults shared by the Arduino entry scripts.
(provide server-address device-name pid-name ema-name
         heater-key sample-key room-key power-key
         smooth-key setpoint-key output-key p-key i-key d-key
         physical-keys measurement-keys max-age-ms)

(define server-address "127.0.0.1:7240")
(define device-name "furnace1")
(define pid-name "loop")
(define ema-name "smooth")

(define (device-key parameter)
  (string-append device-name "/" parameter))

(define (component-key component output)
  (string-append "processing/" component "/" output))

(define heater-key (device-key "heater_temperature"))
(define sample-key (device-key "sample_temperature"))
(define room-key (device-key "room_temperature"))
(define power-key (device-key "power"))

(define smooth-key (component-key ema-name "value"))
(define setpoint-key (component-key pid-name "setpoint"))
(define output-key (component-key pid-name "output"))
(define p-key (component-key pid-name "p"))
(define i-key (component-key pid-name "i"))
(define d-key (component-key pid-name "d"))

(define physical-keys (list heater-key sample-key room-key power-key))
(define measurement-keys
  (append physical-keys (list smooth-key setpoint-key output-key p-key i-key d-key)))

(define max-age-ms 5000)
