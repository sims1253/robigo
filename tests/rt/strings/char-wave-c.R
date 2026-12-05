# Character builtins: abbreviate, strtrim, substr<-

# substr<- / substring<-
x <- c(a = "abcdef", b = "123456", c = NA_character_)
substr(x, 2, 4) <- "XY"
print(x)
u <- c("caf\u00e9!", "\u00e9l\u00e8ve")
substr(u, 2, 3) <- "\u00fc\u00f6"
print(u)
y <- c("hello", "world")
substring(y, 3) <- c("ZZ", "Q")
print(y)
print(tryCatch(.Internal(`substr<-`(1:3, 1L, 2L, "a")), error = conditionMessage))

# abbreviate
print(abbreviate(c("Alabama", "Alaska", "Arizona", "Arkansas", "California"), minlength = 4))
print(abbreviate(c("one two three", "alpha beta"), minlength = 4, use.classes = FALSE))
print(abbreviate(c("abc", NA_character_, "defghij"), minlength = 3))
w <- tryCatch(
  .Internal(abbreviate(c("caf\u00e9 au lait"), 4L, TRUE)),
  warning = function(e) list(msg = conditionMessage(e), val = suppressWarnings(.Internal(abbreviate(c("caf\u00e9 au lait"), 4L, TRUE))))
)
print(w)

# strtrim
s <- c(a = "abcdef", b = "1234", c = NA_character_)
print(strtrim(s, 3))
print(strtrim(s, c(2, 4, 1)))
print(strtrim(c("\u4e2d\u6587abc", "caf\u00e9"), c(4, 3)))
print(tryCatch(strtrim("abc", -1), error = conditionMessage))
# Latin-1 marked input preserves valid encoding after strtrim
lat <- "caf\xe9"
Encoding(lat) <- "latin1"
st <- strtrim(lat, 4)
print(st)
print(Encoding(st))
# Bytes-marked non-ASCII input raises translation error in abbreviate
b <- "caf\xe9 au lait"
Encoding(b) <- "bytes"
print(tryCatch(.Internal(abbreviate(b, 4L, TRUE)), error = conditionMessage))
