# findFunDef's get() runs an active binding of the called name at the
# compile, the notes suppressed or not.
invisible(compiler::enableJIT(2))
makeActiveBinding("myfun", function() {
    cat("active\n")
    function() 9
}, .GlobalEnv)
f <- function(x) { if (x) myfun(); 7 }
print(f(FALSE))
print(f(FALSE))
