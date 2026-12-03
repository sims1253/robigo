# The boot heap's freeze keeps reference counts: a value base holds once
# reads as GNU R's count, not as shared, so a replacement internal that
# GNU R lets write into it (count 1, and the builtin's argument list
# counts nothing) writes into it here too, and the binding sees it. Until
# docs/ledger/g3/2026-12-03-h-frozen-counts.md the freeze set a frozen
# object's count to the maximum: `comment<-` wrote into a copy and
# comment(base::nchar) read NULL.
# (the first collection after the boot is the freeze: what follows reads
# frozen objects)
invisible(gc())
invisible(.Internal("comment<-"(base::nchar, "frozen at the boot")))
print(comment(base::nchar))
invisible(.Internal("comment<-"(nlevels, "forced after the boot")))
print(comment(nlevels))
invisible(gc())
invisible(.Internal("comment<-"(nlevels, "after a second collection")))
print(comment(nlevels))
# a second reference makes it shared: the internal writes into a copy, in
# GNU R as here
f <- base::trimws
invisible(.Internal("comment<-"(base::trimws, "shared")))
print(comment(base::trimws))
rm(f)
# a modify through a second binding copies: base's value is unchanged
x <- base::month.abb
x[1] <- "jan"
print(base::month.abb[1])
print(x[1])
