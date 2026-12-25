# Force a batch lookup on both dimensions, including duplicate dimnames.
rn <- c("a", "a", "", NA, "NA", paste0("r", 6:20))
cn <- paste0("c", 1:20)
m <- matrix(1:400, 20, dimnames = list(rn, cn))
i <- cbind(c("a", "NA", NA, "r20"), c("c1", "c2", "c20", "c20"))
print(m[i])
m[i] <- 0L
print(c(m[i], m[2,1]))
print(m[matrix(character(), 0, 2)])
bad <- function(e) print(list(conditionMessage(e), e$subscript, e$index))
j <- i
j[4,1] <- "unknown"
j[1,2] <- "bad column"
tryCatch(m[j], error = bad)
j[4,1] <- "r6"
tryCatch(m[j] <- 1L, error = bad)
j[1,1] <- ""
tryCatch(m[j], error = bad)
a <- array(1:800, c(20,20,2), dimnames = list(rn,cn,c("x","y")))
k <- cbind(i, c("y","x","y","y"))
print(a[k])
a[k] <- -1L
print(a[k])
