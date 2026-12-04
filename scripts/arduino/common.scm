(require-builtin steel/time)
(require "config.scm")

(provide connect! wait-ready! subscribe! sub! unsub! sub-all! field find-record)

;; Wait for the asynchronous connection to become ready.
;; Only the Steel worker sleeps; Rust continues processing I/O and GUI.
(define (wait-ready! attempts)
  (let ((status (lab/status)))
    (cond
      ((equal? status "Ready") #t)
      ((equal? status "Stopped") #f)
      ((<= attempts 0) #f)
      (else
        (time/sleep-ms 100)
        (wait-ready! (- attempts 1))))))

;; Reuse an existing connection; its remote address is not rechecked.
(define (connect!)
  (let ((status (lab/status)))
    (cond
      ((equal? status "Ready") #t)
      ((equal? status "Connecting") (wait-ready! 100))
      ((equal? status "Stopped")
       (and (lab/connect! server-address)
            (wait-ready! 100)))
      (else #f))))

;; One confirmed subscription for plots, readouts and scenario waits.
(define (subscribe!)
  (lab/subscribe! measurement-keys))

(define (sub! key)
  (lab/subscribe! (list key)))

(define (unsub! key)
  (lab/unsubscribe! (list key)))

(define (sub-all!)
  (lab/subscribe! physical-keys))

;; Read a required field from a server response.
(define (field record key)
  (let ((entry (assoc key record)))
    (if entry
        (cadr entry)
        (error (string-append "Missing field: " key)))))

;; Return the first matching record, or #f.
(define (find-record predicate records)
  (cond
    ((null? records) #f)
    ((predicate (car records)) (car records))
    (else (find-record predicate (cdr records)))))
