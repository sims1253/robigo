twice <- function(x) .Call(C_twice, x)
checkpos <- function(n) .Call(C_checkpos, n)
globalenv_c <- function() .Call(C_globalenv)
