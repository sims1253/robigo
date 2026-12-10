# as.character() of an integer range is a deferred_string ALTREP in GNU R:
# serialize() writes its ALTREP_SXP form (class, state, attributes)
x <- as.character(1:5)
r <- serialize(x, NULL, xdr = FALSE)
cat(length(r), "\n")
print(r[24:60])
print(identical(unserialize(r), x))
