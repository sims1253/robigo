# version.c's Version (R.version): the platform's identity, which GNU R
# reports as configure found it (x86_64-pc-linux-gnu / x86_64 here,
# aarch64-unknown-linux-gnu / aarch64 on aarch64 Linux: robigo-rtbuiltins'
# version tests check those), so this case runs on the architecture it was
# recorded on (version-platform.requires).
v <- .Internal(Version())
for (n in c("platform", "arch", "os", "system")) cat(n, ":", v[[n]], "\n")
cat(R.version$platform, R.version$arch, "\n")
