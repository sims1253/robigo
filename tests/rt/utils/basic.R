library(utils)

# head / tail
print(head(1:10, 3L))
print(tail(1:10, 3L))
print(head(1:5, -2L))
print(tail(1:5, -2L))
df <- data.frame(a = 1:6, b = letters[1:6])
print(head(df, 2L))
print(tail(df, 2L))

# object.size (exact GNU R 4.6.2 LP64 sizes)
cat("size NULL:", as.numeric(object.size(NULL)), "\n")
cat("size 1:10:", as.numeric(object.size(1:10)), "\n")
cat("size rep a:", as.numeric(object.size(rep("abc", 10))), "\n")
cat("size list:", as.numeric(object.size(list(1L, 2.0, "x"))), "\n")

# combn
print(combn(4L, 2L))
print(combn(4L, 2L, sum))

# modifyList
x <- list(a = 1, b = list(c = 2, d = 3), e = 4)
y <- list(b = list(c = 99), f = 5)
print(modifyList(x, y))

# URLencode / URLdecode
cat("URLencode:", URLencode("hello world/a+b"), "\n")
cat("URLdecode:", URLdecode("hello%20world/a%2Bb"), "\n")

# glob2rx
cat("glob2rx:", glob2rx("*.R"), glob2rx("foo?.txt"), "\n")

# packageDescription
cat("pkgDesc utils:", packageDescription("utils")$Package, "\n")
cat("pkgDesc datasets:", packageDescription("datasets")$Package, "\n")

# getS3method
cat("getS3method:", is.function(getS3method("head", "default")), "\n")

# capture.output to file
tf <- tempfile(fileext = ".txt")
capture.output({
  cat("line1\n")
  print(1:3)
}, file = tf)
print(readLines(tf))
unlink(tf)

# charClass (S7)
print(charClass("A\u00e9", "alpha"))
print(charClass(160L, "space"))
print(charClass(1632L, "alpha"))
print(charClass(888L, "print"))

# output textConnection synchronization, incomplete, locking, and append (S14, S15, S17, S18)
con_w <- textConnection("tc_out", "w")
cat("locked before write:", bindingIsLocked("tc_out", environment()), "\n")
writeLines("first", con_w)
cat("locked after write:", bindingIsLocked("tc_out", environment()), "\n")
cat("tc_out after writeLines:", tc_out, "| value:", textConnectionValue(con_w), "\n")
cat("partial", file = con_w)
cat("isIncomplete partial:", isIncomplete(con_w), "\n")
cat(" done\n", file = con_w)
cat("isIncomplete after nl:", isIncomplete(con_w), "| tc_out:", paste(tc_out, collapse = ";"), "\n")
sink(con_w)
cat("from sink\n")
sink()
cat("tc_out after sink:", paste(tc_out, collapse = ";"), "\n")
close(con_w)
cat("locked after close:", bindingIsLocked("tc_out", environment()), "\n")

# message sink with options(warn = 1) (S14)
con_msg <- textConnection("tc_msg", "w")
old_warn <- options(warn = 1)
sink(con_msg, type = "message")
warning("now")
cat("tc_msg during sink:", length(tc_msg) > 0L, grepl("now", tc_msg[1]), "\n")
sink(type = "message")
options(old_warn)
close(con_msg)

# append-mode preserves NA_character_ and names when untouched, locks on open (S17, S18)
tc_keep <- c(a = "x", b = NA_character_)
con_k <- textConnection("tc_keep", "a")
cat("append locked on open:", bindingIsLocked("tc_keep", environment()), "\n")
close(con_k)
cat("append untouched identical:", identical(tc_keep, c(a = "x", b = NA_character_)),
    "unlocked:", !bindingIsLocked("tc_keep", environment()), "\n")
con_k2 <- textConnection("tc_keep", "a")
writeLines("z\u00e9", con_k2)
close(con_k2)
cat("append NA preserved:", is.na(tc_keep[2]), "| names:", paste(names(tc_keep), collapse = ","),
    "| enc:", Encoding(tc_keep[3]), "\n")

# manually locked binding before first write (S18)
con_ml <- textConnection("tc_ml", "w")
lockBinding("tc_ml", environment())
writeLines("ok", con_ml)
close(con_ml)
cat("manual lock write:", tc_ml, "\n")

w_app <- NULL
con_a <- withCallingHandlers(
  textConnection("tc_new_app", "a"),
  warning = function(e) {
    w_app <<- conditionMessage(e)
    invokeRestart("muffleWarning")
  }
)
cat("append warning:", w_app, "| exists:", exists("tc_new_app"), "| len:", length(tc_new_app), "\n")
close(con_a)

# anonymous binary file round trip (S16) and buffered text seek (S19)
fb <- file("", "w+b")
writeBin(1:4, fb)
seek(fb, 0)
print(readBin(fb, integer(), 4L))
close(fb)

tf_seek <- tempfile()
writeLines(c("alpha", "beta", "gamma"), tf_seek)
con_s <- file(tf_seek, "r")
cat("seek read1:", readLines(con_s, 1L), "| tell:", seek(con_s), "\n")
cat("seek 0 cur:", seek(con_s, 0, origin = "current"), "| read2:", readLines(con_s, 1L), "\n")
close(con_s)
con_s2 <- file(tf_seek, "r")
invisible(readLines(con_s2, 1L))
cat("seek NaN:", seek(con_s2, NaN), seek(con_s2), "\n")
close(con_s2)
unlink(tf_seek)

# system intern status 127 cmdError, intern=FALSE 127 warning, and SIGTERM (S20)
e127 <- tryCatch(system("exit 127", intern = TRUE), error = function(e) e)
cat("sys 127:", conditionMessage(e127), "| class:", paste(class(e127), collapse = ","), "| cmd:", e127$cmd, "\n")
w127 <- NULL
s127 <- withCallingHandlers(
  system("exit 127"),
  warning = function(e) {
    w127 <<- conditionMessage(e)
    invokeRestart("muffleWarning")
  }
)
cat("sys no-intern 127:", s127, "| warn:", w127, "\n")
cat("sys no-intern TERM:", system("kill -TERM $$"), "\n")
r_term <- system("kill -TERM $$", intern = TRUE)
cat("sys TERM:", length(r_term), is.null(attr(r_term, "status")), "\n")

# unlink directory without recursive (S4)
td <- tempfile("dir_")
dir.create(td)
cat("unlink dir non-recursive:", unlink(td, recursive = FALSE), dir.exists(td), "\n")
cat("unlink dir recursive:", unlink(td, recursive = TRUE), dir.exists(td), "\n")
