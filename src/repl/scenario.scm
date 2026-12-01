(lambda (schedule! install-exit! take-exit! prepare-wait! entered! check-scope!)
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

  (define (resume continuation)
    (with-exit (lambda () (continuation void))))

  (define (start! thunk)
    (if (and (procedure? thunk) (not (continuation? thunk)))
        (schedule! thunk)
        (error "scenario/start! expects a procedure callable with zero arguments")))

  (define (sleep! milliseconds)
    (prepare-wait! milliseconds)
    (call/cc (lambda (continuation) (leave! (list #f continuation))))
    (entered!)
    void)

  (list dispatch resume start! sleep!))
