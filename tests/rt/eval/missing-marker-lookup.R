# Evaluating the empty symbol R_MissingArg (the value of a missing
# argument) looks it up like any symbol. It is its own value only in the
# base frame (names.c: mkSymMarker sets its SYMVALUE), so a lookup that
# reaches base finds it, which is the missing-argument error, and one that
# ends at the empty environment is "object '' not found". rlang's
# eval_tidy(quo()) evaluates it in the empty environment.
try_eval <- function(e) tryCatch(eval(alist(x = )$x, e), error = function(e) c(class(e)[1L], conditionMessage(e)))
try_eval(emptyenv())
try_eval(new.env(parent = emptyenv()))
try_eval(list2env(list(a = 1), parent = emptyenv()))
try_eval(globalenv())
try_eval(baseenv())
try_eval(.BaseNamespaceEnv)
try_eval(new.env(parent = baseenv()))
try_eval(new.env(parent = new.env(parent = .BaseNamespaceEnv)))
try_eval(new.env())
try_eval(environment(sum))
try_eval(list(a = 1))
f <- function() eval(alist(x = )$x, environment())
tryCatch(f(), error = conditionMessage)
tryCatch(evalq(x, list(x = alist(x = )$x), emptyenv()), error = function(e) c(class(e)[1L], conditionMessage(e)))
# a global environment whose enclosure is the empty one does not reach base
old <- parent.env(globalenv())
parent.env(globalenv()) <- emptyenv()
r <- try_eval(globalenv())
parent.env(globalenv()) <- old
r
