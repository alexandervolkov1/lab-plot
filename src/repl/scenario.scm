(lambda (schedule! install-exit! take-exit! prepare-wait! entered! check-scope!
         prepare-measurement! schedule-connected!)
  (define (leave! result)
    (let ((exit (take-exit!)))
      (exit result)))

  (define (with-exit thunk)
    (call/cc
      (lambda (exit)
        (install-exit! exit)
        ;; A resumed computation must look up the current exit after the
        ;; original thunk returns.
        (leave! (list #t (thunk))))))

  (define (dispatch thunk id)
    (with-exit
      (lambda ()
        (dynamic-wind
          (lambda () (check-scope! id))
          thunk
          (lambda () void)))))

  (define (resume continuation result)
    (with-exit (lambda () (continuation result))))

  (define (check predicate value)
    (predicate value))

  (define (start! thunk)
    (if (and (procedure? thunk) (not (continuation? thunk)))
        (schedule! thunk)
        (error "scenario/start! expects a procedure callable with zero arguments")))

  (define (start-connected! thunk)
    (if (and (procedure? thunk) (not (continuation? thunk)))
        (schedule-connected! thunk)
        (error "scenario/start-connected! expects a procedure callable with zero arguments")))

  (define (sleep! milliseconds)
    (prepare-wait! milliseconds)
    (call/cc (lambda (continuation) (leave! (list #f continuation))))
    (entered!)
    void)

  (define (wait-until! key predicate max-age-ms timeout-ms)
    (if (and (procedure? predicate) (not (continuation? predicate)))
        (prepare-measurement! key predicate max-age-ms timeout-ms)
        (error "scenario/wait-until! expects a predicate callable with one argument"))
    (let ((result (call/cc (lambda (continuation) (leave! (list #f continuation))))))
      (entered!)
      (if (car result) (cadr result) (error (cadr result)))))

  (list dispatch resume start! sleep! wait-until! check start-connected!))
