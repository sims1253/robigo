# The JIT's routing: a lazy-load fetch of a record holding an ALTREP
# object (deferred_string, wrapping compact_intseq) that robigo-rt's reader
# cannot read without running code: the compile goes to cmp.R
# (tests/rt/jit-handoffs.txt: force), which forces the promise as GNU R
# does.
options(keep.source = FALSE)
# GNU R 4.6.2: serialize(as.character(1:8), NULL, ascii = TRUE).
record <- charToRaw(paste0("A\n3\n263682\n197888\n5\nUTF-8\n",
  "238\n2\n1\n262153\n15\ndeferred_string\n2\n1\n262153\n4\nbase\n",
  "2\n13\n1\n16\n254\n2\n238\n2\n1\n262153\n14\ncompact_intseq\n",
  "2\n767\n2\n13\n1\n13\n254\n14\n3\n8\n1\n1\n254\n13\n1\n0\n254\n"))
db <- file.path(tempdir(), "review-deferred-string")
writeBin(record, paste0(db, ".rdb"))
saveRDS(list(variables = list(callee = c(0L, length(record))),
             references = list(), compressed = FALSE), paste0(db, ".rdx"))
lazyLoad(db, envir = globalenv())
f <- function(x) { if (x < 0L) callee(x); x + 1L }
print(f(1L))
print(f(2L))
print(f(3L))
