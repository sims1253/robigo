# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# A non-local exit from R code a JIT compile runs leaves the JIT off:
# R_execClosure sets R_jit_enabled to 0 around R_cmpfun and
# R_compileAndExecute around R_compileExpr, and puts it back only when the
# compile returns (eval.c:2345-2349, 1934-1938), which a longjmp to an
# outer handler skips. An active compilerOptions binding signals a
# condition that an outer tryCatch takes, at a closure's compile and at a
# top-level loop's.
o <- compiler:::compilerOptions
leave <- function() {
  cat("read\n")
  signalCondition(structure(class = c("leave", "condition"), list(message = "leave", call = NULL)))
  TRUE
}
rm("suppressAll", envir = o)
makeActiveBinding("suppressAll", leave, o)
f <- function() { for (i in 1:2) NULL; 1 }
print(tryCatch(f(), leave = function(c) "left the compile"))
print(compiler::enableJIT(-1L))
invisible(compiler::enableJIT(3L))
print(tryCatch({ for (i in 1:2) NULL; "ran" }, leave = function(c) "left the loop's compile"))
print(compiler::enableJIT(-1L))
invisible(compiler::enableJIT(3L))
rm("suppressAll", envir = o)
assign("suppressAll", TRUE, envir = o)
print(f())
