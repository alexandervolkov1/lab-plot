(define (scenario-demo!)
  (let ((x 10))
    (scenario/sleep! 1200)
    (set! x (+ x 5))
    (scenario/sleep! 800)
    x))

(ui/panel-add! "scenario-demo" "Scenario demo")
(ui/button-add! "scenario-demo" "start" "Start"
  (lambda () (scenario/start! scenario-demo!)))
(ui/button-add! "scenario-demo" "status" "Status" scenario/status)
(ui/button-add! "scenario-demo" "cancel" "Cancel" scenario/cancel!)
(ui/show!)
