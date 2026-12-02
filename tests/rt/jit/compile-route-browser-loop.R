# The JIT's routing, for a top-level loop that may call browser(): the
# loop's compile goes to cmp.R (tests/rt/jit-handoffs.txt: browser), which
# declines it as GNU R's does.
options(keep.source = FALSE)
eval(quote(for (i in 1:3) {
  if (i < 0L) browser()
  print(i)
}), globalenv())
