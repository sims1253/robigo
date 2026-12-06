# Regression tests for Sol Round 1 findings (S2-S9).

# S2: .primTrace on inlined AST op (`+`) with JIT off + do.call
old_jit <- compiler::enableJIT(0)
.primTrace(`+`)
f_add <- function(x) x + 1
f_add(5)
.primUntrace(`+`)
f_add(5)

f_dc <- function(x) x * 2
.primTrace(f_dc)
do.call(f_dc, list(2))
.primUntrace(f_dc)
invisible(compiler::enableJIT(old_jit))

# S3: stepping through parenthesized if and condition entering browser()
f_paren_if <- function() {
  (if (TRUE) cat("yes\n"))
  cat("after_paren_if\n")
}
debugonce(f_paren_if)
f_paren_if()
n
n
n
n

f_cond_br <- function() {
  if ({ browser(); TRUE }) cat("branch\n")
  cat("after_cond_br\n")
}
f_cond_br()
n
n
c

# S4: loop starting without RDEBUG restores RDEBUG=0 on exit after browser() inside
f_loop_restore <- function() {
  for (i in 1L) {
    browser()
  }
  cat("after_loop_no_prompt\n")
}
f_loop_restore()
n
cat("next_top_level\n")

# S5: debugged for() over factor yields character labels; non-vector errors
f_factor <- function() {
  out <- character()
  for (v in factor(c("b", "a"))) out <- c(out, v)
  out
}
debugonce(f_factor)
f_factor()
c

f_bad_seq <- function() {
  for (i in quote(x)) i
}
debugonce(f_bad_seq)
tryCatch(f_bad_seq(), error = function(e) conditionMessage(e))
c

# S6: as.pairlist(numeric()) does not mark NULL as traced
x_empty <- numeric()
invisible(tracemem(x_empty))
pl <- as.pairlist(x_empty)
cat("null_not_traced:", is.null(retracemem(NULL)), "\n")
untracemem(x_empty)

# S7: tracemem identity survives gc() (even under ROBIGO_GC_MOVE=1)
x_gc <- c(1, 2)
id_gc <- tracemem(x_gc)
invisible(gc())
cat("gc_id_stable:", identical(id_gc, retracemem(x_gc)), "\n")
untracemem(x_gc)

# S8: shadowing `if` with another special (`quote`) inside a debugged function
f_shadow_if <- function() {
  `if` <- .Primitive("quote")
  tryCatch(if (TRUE) 42, error = function(e) conditionMessage(e))
}
debugonce(f_shadow_if)
f_shadow_if()
c

# --- Sol Round 2 regressions (S2, S4, S8, S9, S11-S15) ---

# S2: Eval traces compiled specials (`if`) and traces `+` before arg error
old_jit2 <- compiler::enableJIT(0)
.primTrace(`if`)
f_tr_if <- function(x) if (x) 1L else 2L
f_tr_if(TRUE)
.primUntrace(`if`)

.primTrace(`+`)
f_tr_add_err <- function() stop("arg") + 1
tryCatch(f_tr_add_err(), error = function(e) conditionMessage(e))
.primUntrace(`+`)
invisible(compiler::enableJIT(old_jit2))

# S4: for() saves RDEBUG before evaluating sequence expression
f_for_seq_br <- function() {
  for (i in { browser(); 1:2 }) cat(i, "\n")
  cat("after_for_seq_br\n")
}
f_for_seq_br()
n
n
n
cat("top_after_for_seq_br\n")

# S8: active binding returning `quote` invoked only once when debugged
ab_count <- 0L
e_ab <- new.env(parent = baseenv())
makeActiveBinding("if", function() { ab_count <<- ab_count + 1L; .Primitive("quote") }, e_ab)
f_ab <- eval(quote(function() tryCatch(if (TRUE) 42, error = function(e) conditionMessage(e))), e_ab)
debugonce(f_ab)
f_ab()
c
cat("ab_count:", ab_count, "\n")

# S11: compiled bytecode traces `sum` before arg error
f_bc_sum <- compiler::cmpfun(function() sum(stop("arg"), 2))
.primTrace(sum)
tryCatch(f_bc_sum(), error = function(e) conditionMessage(e))
.primUntrace(sum)

# S12: as.list(pairlist) and as.integer(list) do not propagate RTRACE
pl_tr <- pairlist(1, 2)
invisible(tracemem(pl_tr))
v_from_pl <- as.list(pl_tr)
cat("as_list_pl_untraced:", is.null(retracemem(v_from_pl)), "\n")
untracemem(pl_tr)

l_tr <- list(1L, 2L)
invisible(tracemem(l_tr))
i_from_l <- as.integer(l_tr)
cat("as_int_list_untraced:", is.null(retracemem(i_from_l)), "\n")
untracemem(l_tr)

# S13: while condition entering browser() steps unbraced body + (while) prompt; repeat does not prompt body
f_while_cond_br <- function() {
  k <- 0L
  while ({ if (k == 0L) browser(); k < 1L }) k <- k + 1L
  k
}
f_while_cond_br()
n
n
n

f_repeat_br <- function() {
  k <- 0L
  repeat {
    if (k == 0L) browser()
    k <- k + 1L
    if (k >= 2L) break
  }
  k
}
f_repeat_br()
n
n
n
n
c

# S14: debugged if ("bad") 1 reports "argument is not interpretable as logical"
f_bad_if <- function() {
  tryCatch(if ("bad") 1, error = function(e) conditionMessage(e))
}
debugonce(f_bad_if)
f_bad_if()
n
n

# S15: browser(skipCalls = NA_integer_) does not panic
f_skip_na <- function() browser(skipCalls = NA_integer_)
f_skip_na()
c

# S9: stepping from browser() inside a source-retaining function keeps filename#line
sf <- srcfilecopy("named.R", c(
  "f_srcref <- function() {",
  "  browser()",
  "  x <- 1L",
  "  x + 1L",
  "}"
))
eval(parse(text = sf$lines, srcfile = sf, keep.source = TRUE))
f_srcref()
n
n
n

# --- Sol Round 3 regressions (R3-1 through R3-7) ---

# R3-1: debug evaluator enforces options(expressions = ...)
expr_d <- 1
for (i in seq_len(80L)) expr_d <- as.call(list(as.name("if"), TRUE, expr_d))
f_depth <- eval(call("function", as.pairlist(alist()), expr_d))
old_expr <- options(expressions = 25)
debugonce(f_depth)
tryCatch(f_depth(), error = function(e) cat("depth_caught:", conditionMessage(e), "\n"))
f
options(old_expr)

# R3-2: live .primTrace toggle inside running AST and bytecode activations
old_jit3 <- compiler::enableJIT(0)
f_ast_tog <- function() if ({ .primTrace(`+`); TRUE }) 1 + 2
f_ast_tog()
.primUntrace(`+`)

f_bc_tog <- compiler::cmpfun(function() { .primTrace(sum); sum(1, 2) })
f_bc_tog()
.primUntrace(sum)

g_bc_tog <- compiler::cmpfun(function() { .primTrace(quote); quote(abc) })
g_bc_tog()
.primUntrace(quote)

# R3-3: bytecode computed heads `(f)(123)` and `base::quote(foo)` do not trace
f_id <- identity
g_comp <- compiler::cmpfun(function() (f_id)(123))
.primTrace(f_id)
g_comp()
.primUntrace(f_id)

h_comp <- compiler::cmpfun(function() base::quote(foo))
.primTrace(quote)
h_comp()
.primUntrace(quote)
invisible(compiler::enableJIT(old_jit3))

# R3-4: nested block restores caller srcref
sf2 <- srcfilecopy("nested.R", c(
  "f_nested_sr <- function() {",
  "  if ({ browser(); TRUE }) cat('ok\\n')",
  "  cat('after\\n')",
  "}"
))
eval(parse(text = sf2$lines, srcfile = sf2, keep.source = TRUE))
f_nested_sr()
n
n
n

# R3-5: as.expression(traced_list) keeps RTRACE and sprintf("%d", traced_double) reports tracemem
capture_tm <- function(expr) {
  tf <- tempfile()
  sink(tf)
  on.exit(sink(), add = TRUE)
  eval.parent(substitute(expr))
  sink()
  on.exit()
  gsub("0x[0-9a-f]+", "0xADDR", readLines(tf))
}
x_expr <- list(1L)
invisible(tracemem(x_expr))
out_expr <- capture_tm({ y_expr <- as.expression(x_expr) })
print(out_expr)
cat("as_expression_traced:", !is.null(retracemem(y_expr)), "\n")
untracemem(x_expr)
untracemem(y_expr)

x_spr <- c(1, 2)
invisible(tracemem(x_spr))
out_spr <- capture_tm({ s_spr <- sprintf("%d", x_spr) })
print(out_spr)
print(s_spr)
untracemem(x_spr)

# R3-7: browser(skipCalls = "bad") under warn=2 in already-debugged frame
old_w <- options(warn = 2)
f_skip_dbg <- function() browser(skipCalls = "bad")
debugonce(f_skip_dbg)
tryCatch(f_skip_dbg(), error = function(e) cat("caught:", conditionMessage(e), "\n"))
n
cat("in_browser_ok\n")
c
options(old_w)

# --- Sol Round 4 regressions (R4-2, R4-3, R4-5, R4-6, R4-7, R4-8) ---

# R4-2: unguarded bytecode (optimize = 3) observes live .primTrace() changes
old_opt4 <- compiler::setCompilerOptions(optimize = 3)
f_opt3 <- compiler::cmpfun(function() { .primTrace(is.array); is.array(1L) }, options = list(optimize = 3))
f_opt3()
.primUntrace(is.array)
invisible(compiler::setCompilerOptions(optimize = old_opt4$optimize))

# R4-3: copying a traced closure neither prints tracemem nor traces the copy
f_tr_copy <- function() 1L
.primTrace(f_tr_copy)
g_tr_copy <- f_tr_copy
out_copy_clo <- capture_tm({ attr(g_tr_copy, "a") <- 1L })
cat("copy_clo_tm_lines:", length(out_copy_clo), "\n")
g_tr_copy()
.primUntrace(f_tr_copy)

# R4-5: direct closure applications (forceAndCall, lapply, UseMethod) do not trace
old_jit4 <- compiler::enableJIT(0)
f_dir <- function(x) x + 1L
.primTrace(f_dir)
forceAndCall(1L, f_dir, 1L)
lapply(1:2, f_dir)
gen_r4 <- function(x) UseMethod("gen_r4")
gen_r4.foo <- function(x) 99L
.primTrace(gen_r4.foo)
gen_r4(structure(1L, class = "foo"))
.primUntrace(gen_r4.foo)
.primUntrace(f_dir)

# R4-6: symbol condition forcing a promise that enters browser() steps branch
f_prom_cond <- function(x = { browser(); TRUE }) if (x) cat("branch\n")
f_prom_cond()
n
n
n
invisible(compiler::enableJIT(old_jit4))

# R4-7: encoded function names (Latin-1 spelling of UTF-8 name) work in debug()
assign("\u00e9", function() 7L)
nm_lat1 <- "\xe9"
Encoding(nm_lat1) <- "latin1"
debug(nm_lat1)
cat("latin1_debugged:", isdebugged(nm_lat1), "\n")
undebug(nm_lat1)

# R4-8: tracingState / debuggingState reject non-vector invalid arguments
cat("ts_fun:", tryCatch(tracingState(function() NULL), error = function(e) conditionMessage(e)), "\n")
cat("ts_sym:", tryCatch(tracingState(as.name("x")), error = function(e) conditionMessage(e)), "\n")
cat("ds_fun:", tryCatch(debuggingState(function() NULL), error = function(e) conditionMessage(e)), "\n")

# --- Sol Round 5 regressions (R5-1 through R5-4) ---

# R5-1: optimize = 3 unguarded GETBUILTIN sees live .primTrace() across calls and promise forcing
old_opt5 <- compiler::setCompilerOptions(optimize = 3)
f_r5_opt3 <- compiler::cmpfun(function() is.array(1L), options = list(optimize = 3))
invisible(f_r5_opt3())
.primTrace(is.array)
invisible(f_r5_opt3())
.primUntrace(is.array)

g_r5_opt3 <- compiler::cmpfun(function(x) { x; is.array(1L) }, options = list(optimize = 3))
invisible(g_r5_opt3({ .primTrace(is.array); NULL }))
.primUntrace(is.array)
invisible(compiler::setCompilerOptions(optimize = old_opt5$optimize))

# R5-2: conditional dead assignment does not suppress branch stepping on promise condition
old_jit5 <- compiler::enableJIT(0)
f_r5_cond <- function(x = { browser(); TRUE }) {
  if (FALSE) x <- FALSE
  if (x) cat("branch_r5\n")
}
f_r5_cond()
n
n
n
invisible(compiler::enableJIT(old_jit5))

# R5-3: tracingState / debuggingState treat empty environments as length 0
cat("ts_env:", tracingState(new.env()), "\n")
cat("ds_emptyenv:", debuggingState(emptyenv()), "\n")

# R5-4: retracemem translates Latin-1 previous string and marks before "bytes" error
p_lat1 <- "\xe9"
Encoding(p_lat1) <- "latin1"
v_r5 <- 1L + 0L
out_r5_lat1 <- capture_tm({ retracemem(v_r5, p_lat1) })
cat("retracemem_lat1:", gsub("0x[0-9a-fA-F]+", "0xADDR", out_r5_lat1), "\n")
untracemem(v_r5)

p_bytes <- "\xe9"
Encoding(p_bytes) <- "bytes"
v_r5b <- 2L + 0L
err_r5_bytes <- tryCatch(retracemem(v_r5b, p_bytes), error = function(e) conditionMessage(e))
cat("retracemem_bytes_err:", err_r5_bytes, "\n")
# Object must still be marked after the translation error
out_r5_still <- capture_tm({ v_r5b[1L] <- 3L })
cat("retracemem_bytes_marked:", length(out_r5_still) > 0L, "\n")
untracemem(v_r5b)



