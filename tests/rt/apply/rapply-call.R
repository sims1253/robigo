obj <- list(a = 1L, b = list(c = 2L, d = "d", e = NULL))
for (how in c("list", "replace", "unlist")) {
    print(rapply(obj, function(z, y) z + y, classes = "integer",
                 deflt = "other", how = how, y = 4L))
}
print(rapply(obj, function(z) substitute(z), how = "replace"))
