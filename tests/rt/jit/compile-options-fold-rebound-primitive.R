# `+` rebound in base to another primitive (`<<-`): cmp.R's getFoldFun
# reads the binding when its one pass meets `+`("probe", TRUE), after the
# function literal's reads, which print the global `probe`; it is still
# FALSE after the compile.
o <- compiler:::compilerOptions
env <- baseenv()
plus <- base::`+`
unlockBinding("+", env)
probe <- FALSE
rm("optimize", envir = o)
makeActiveBinding("optimize", function() { print(probe); 2 }, o)
assign("+", .Primitive("<<-"), envir = env)
f <- function() {
    for (i in 1:2) NULL
    if (1L == 1L) g <- function() NULL
    if (`+`("probe", TRUE)) NULL
    3
}
r <- f()
assign("+", plus, envir = env)
print(r)
