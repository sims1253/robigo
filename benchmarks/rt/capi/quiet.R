# Linux, from the checkout root. Set bin to the robigo or Rscript under test.
# cc -O3 -shared -fPIC -I"$("$bin" -e 'cat(R.home("include"))')" benchmarks/rt/capi/quiet.c -o /tmp/quiet.so
# "$bin" benchmarks/rt/capi/quiet.R /tmp/quiet.so
dyn.load(commandArgs(TRUE)[1])
x <- structure(42L, key = 2L, names = "a")
df <- data.frame(x = 1:3)
for (i in 1:5) invisible(.Call("capi_quiet", x, df, 42.5, TRUE))
