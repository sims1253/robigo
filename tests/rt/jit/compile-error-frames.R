# R code run inside a compile sees cmp.R's frames: tryCmpfun's tryCatch
# frames and cmp.R's own. A calling handler's sys.function(-1) and
# parent.frame() (its caller is the warning's restart code); the traceback
# of its stop(), which leaves the call, has cmp.R's calls. Run under
# LC_ALL=C.
f <- function() { "\u4e2d" <- 1; for (i in 1) NULL; 0 }
h <- function(w) {
  print(names(formals(sys.function(-1L))))
  print(identical(parent.frame(), globalenv()))
  stop("from the handler")
}
withCallingHandlers(f(), warning = h)
