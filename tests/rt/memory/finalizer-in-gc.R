# A finalizer whose object became garbage runs during the collection
# inside gc() (R_RunPendingFinalizers in R_gc), so output captured around
# gc() holds what the finalizer printed, in every repetition. R6's
# test-finalizer checks this with expect_output({ rm(B); gc() }) on an
# object whose finalizer closes over its private environment (#472).
new_object <- function(msg) {
  self <- new.env()
  private <- new.env()
  private$finalize <- function() cat(msg)
  reg.finalizer(self, function(e) private$finalize(), onexit = TRUE)
  self
}
captures <- function(object) paste(utils::capture.output(invisible(object)), collapse = "\n")
in_function <- function() {
  B <- new_object("A BC was just deleted")
  captures({ rm(B); gc() })
}
table(vapply(1:10, function(i) in_function(), ""))
in_eval <- function() eval(quote({
  B <- new_object("deleted in eval")
  captures({ rm(B); gc() })
}), new.env())
table(vapply(1:10, function(i) in_eval(), ""))
# two objects, collected by one gc(): both finalizers run inside it
two <- function() {
  a <- new_object("a;")
  b <- new_object("b;")
  out <- captures({ rm(a, b); gc() })
  paste(sort(strsplit(out, ";")[[1L]]), collapse = ",")
}
two()
# an object still referenced is not finalized
kept <- new_object("too early")
captures(gc())
rm(kept)
captures(gc())
