# The late freeze keeps reference counts as the boot's does
# (docs/ledger/g3/2026-12-04-h-late-freeze.md): a value base's database
# returns after the boot, which the next collection freezes where base's
# frozen promise holds it, reads as GNU R's count. So a replacement internal
# that GNU R lets write into it writes into it here too, and the binding
# sees it.
# (the first collection after the boot is the boot heap's freeze)
invisible(gc())
# forced after the boot, then late-frozen by the next collection
invisible(nlevels)
invisible(trimws)
invisible(month.abb)
invisible(gc())
invisible(.Internal("comment<-"(nlevels, "late-frozen")))
print(comment(nlevels))
invisible(gc())
print(comment(nlevels))
# a second reference makes it shared: the internal writes into a copy, in
# GNU R as here
f <- trimws
invisible(.Internal("comment<-"(trimws, "shared")))
print(comment(trimws))
rm(f)
# a modify through a second binding copies: base's value is unchanged
x <- month.abb
x[1] <- "jan"
invisible(gc())
print(month.abb[1])
print(x[1])
