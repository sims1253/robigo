# The JIT's routing: base's own write after an unlockBinding of a value no
# compile reads, as Sys.timezone() caches the zone it found (datetime.R:
# 43-47, cacheIt), keeps the compiles V2's: a write in base is counted
# only when it can change a compile (a function, or a value cmp.R or V2
# reads), not the unlock (jit-handoffs.txt lists no hand-off for it).
unlockBinding(".sys.timezone", baseenv())
assign(".sys.timezone", "Europe/Berlin", baseenv())
lockBinding(".sys.timezone", baseenv())
f <- function(x) { for (i in 1L) NULL; x + 1L }
print(f(41L)); print(f(41L)); print(f(41L))
