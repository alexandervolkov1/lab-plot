(require "config.scm")

(provide stage-model! apply-model!)

(define (designer-set! parameter value)
  (lab/set! (string-append device-name "/designer/" parameter) value))

;; Stage values on an Arduino with Designer support. A failed stage stops the caller;
;; earlier confirmed values may already be staged on the device.
(define (stage-model! seed spread fluctuation noise drift)
  (designer-set! "seed" seed)
  (designer-set! "parameter.spread" spread)
  (designer-set! "power.fluctuation" fluctuation)
  (designer-set! "sensor.noise" noise)
  (designer-set! "sensor.drift" drift))

;; Explicitly apply the staged settings. Do not retry an uncertain reply.
(define (apply-model!)
  (lab/invoke-action! (string-append device-name "/apply")))
