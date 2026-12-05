# File and filesystem builtins: file.access, file.copy, file.symlink,
# Sys.readlink, list.dirs, Sys.umask, unlink, setFileTime, file.show.

d <- tempfile("fsops_")
dir.create(d)
on.exit(unlink(d, recursive = TRUE, force = TRUE), add = TRUE)

# file.access
f1 <- file.path(d, "a.txt")
writeLines(c("hello", "world"), f1)
print(unname(file.access(c(f1, file.path(d, "missing"), NA_character_), 0)))
print(unname(file.access(f1, 4)))
print(unname(file.access(f1, 2)))
print(tryCatch(file.access(f1, 8), error = function(e) conditionMessage(e)))
print(tryCatch(file.access(1, 0), error = function(e) conditionMessage(e)))

# file.copy (file, overwrite, recursive dir, copy.date)
sub1 <- file.path(d, "sub1")
sub2 <- file.path(d, "sub2")
dir.create(file.path(sub1, "nested"), recursive = TRUE)
dir.create(sub2)
writeLines("nested content", file.path(sub1, "nested", "n.txt"))
print(file.copy(f1, sub2))
print(file.copy(f1, sub2, overwrite = FALSE))
print(file.copy(f1, sub2, overwrite = TRUE))
print(readLines(file.path(sub2, "a.txt")))
print(file.copy(sub1, sub2, recursive = TRUE))
print(readLines(file.path(sub2, "sub1", "nested", "n.txt")))
print(file.copy(character(0), sub2))

# setFileTime
t0 <- as.POSIXct("2020-01-02 03:04:05", tz = "UTC")
print(Sys.setFileTime(f1, t0))
print(abs(as.numeric(file.info(f1)$mtime) - as.numeric(t0)) < 1)
print(Sys.setFileTime(f1, as.POSIXct("2040-01-02", tz = "UTC")))

# file.symlink & Sys.readlink
lnk <- file.path(d, "link_a")
print(file.symlink(f1, lnk))
print(Sys.readlink(lnk) == f1)
print(Sys.readlink(f1))
print(is.na(Sys.readlink(file.path(d, "no_such_file"))))
print(is.na(Sys.readlink(NA_character_)))

# list.dirs
print(list.dirs(sub1, full.names = FALSE, recursive = TRUE))
print(list.dirs(sub1, full.names = FALSE, recursive = FALSE))
print(sub(sub1, "<SUB1>", list.dirs(sub1, full.names = TRUE, recursive = TRUE), fixed = TRUE))
print(list.dirs(file.path(d, "no_such_dir")))

# Sys.umask
old_um <- Sys.umask(NA)
print(class(old_um))
v_get <- withVisible(Sys.umask(NA))
print(v_get$visible)
v_set <- withVisible(Sys.umask("0027"))
print(v_set$visible)
print(as.character(Sys.umask(NA)))
Sys.umask(old_um)
print(Sys.umask(NA) == old_um)

# file.show
sf <- file.path(d, "show.txt")
writeLines("line one", sf)
file.show(sf, header = "HDR", delete.file = TRUE, pager = "cat")
print(file.exists(sf))

# unlink (single, recursive, force, glob expand, NA, ~)
uf <- file.path(d, "u1.tmp")
uf2 <- file.path(d, "u2.tmp")
writeLines("x", uf)
writeLines("y", uf2)
print(unlink(file.path(d, "u*.tmp"), expand = TRUE))
print(c(file.exists(uf), file.exists(uf2)))
print(unlink(file.path(d, "does_not_exist")))
print(unlink(NA_character_))
print(unlink(sub2, recursive = TRUE, force = TRUE))
print(dir.exists(sub2))
