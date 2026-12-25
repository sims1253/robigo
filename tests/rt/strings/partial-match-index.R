u <- "\u00e9"
l <- iconv(u, "UTF-8", "latin1")
q <- c("", "a", "ab", "d", "b", "c", NA, "NA", u, "absent", "a")
t <- c("ab", "abc", "aa", "b", "b", "cd", "NA", NA, l, "dx", "dy")
for (n in c(0L, NA_integer_, -1L)) {
    print(charmatch(q, t, n))
    big <- c(t, paste0("z", 1:120))
    print(charmatch(q, big, n))
    print(charmatch(q, c("", big), n))
    for (dups in c(FALSE, TRUE)) {
        print(pmatch(q, t, n, dups))
        print(pmatch(rep(q, 12), big, n, dups)[1:22])
    }
}
print(charmatch("", "only"))
print(pmatch(c("f", "foo"), c("foo", "fox")))
