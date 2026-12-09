# match() of objects whose mtfrm() method returns a compact sequence:
# the transformed keys are expanded before they are hashed or scanned
mtfrm.seq <- function(x) seq_len(length(unclass(x)))
s <- structure(c(5, 6, 7), class = "seq")
print(match(s, 2:4))
print(match(2:3, s))
print(match(s, 3L))
print(match(3L, s))
print(s %in% c(1L, 3L))
print(match(s, s))
