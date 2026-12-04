;; For the virtual plant, confirm subscriptions to the temperature and power
;; keys from the REPL before switching between them in Controls.
(define (live-indicators-bind-alarm! key)
  ;; Supply a real, confirmed Boolean key from your server's catalog.
  (ui/bind! "live-demo" "alarm" key 5000))

(ui/panel-add! "live-demo" "Live indicators")
(ui/readout-add! "live-demo" "manual" "Mode" "Monitoring")
(ui/indicator-add! "live-demo" "ready" "Operator ready" #true)
(ui/readout-add! "live-demo" "live" "Observation" "Manual text")
(ui/set-format! "live-demo" "live" "fixed" 2)
(ui/bind! "live-demo" "live" "furnace1/sample_temperature" 5000)
(ui/indicator-add! "live-demo" "alarm" "Alarm" #false)
(ui/set-indicator-colors! "live-demo" "alarm" "#FF0000" "#606060")

(ui/button-add! "live-demo" "temperature" "Show temperature"
  (lambda () (ui/bind! "live-demo" "live" "furnace1/sample_temperature" 5000)))
(ui/button-add! "live-demo" "power" "Show power"
  (lambda () (ui/bind! "live-demo" "live" "furnace1/power" 5000)))
(ui/button-add! "live-demo" "unbind" "Show manual text"
  (lambda () (ui/unbind! "live-demo" "live")))
(ui/button-add! "live-demo" "unbind-alarm" "Show manual alarm"
  (lambda () (ui/unbind! "live-demo" "alarm")))
(ui/show!)
