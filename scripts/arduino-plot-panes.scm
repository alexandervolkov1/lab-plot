;; Run after arduino-start.scm, which creates and binds these four curves.
(plot/pane-rename! "main" "Temperature")
(plot/pane-add! "power" "Heater power")
(plot/pane-add! "room" "Room temperature")
(plot/set-pane! "Heater" "main")
(plot/set-pane! "Sample" "main")
(plot/set-pane! "Power" "power")
(plot/set-pane! "Room" "room")
(plot/set-color! "Heater" "#E57373")
(plot/set-color! "Sample" "#64B5F6")
(plot/set-color! "Power" "#F6B04C")

;; Once the curves have measurements, run (compare-room!) in the REPL.
;; Room's existing history moves to Temperature and continues there.
(define (compare-room!)
  (plot/set-pane! "Room" "main")
  (plot/reset-color! "Heater"))

;; Run (restore-room!) to move Room back and reapply Heater's explicit color.
(define (restore-room!)
  (plot/set-pane! "Room" "room")
  (plot/set-color! "Heater" "#E57373"))
