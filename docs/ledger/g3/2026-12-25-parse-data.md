# 2026-12-25 · 10WH-9 · Linear parse-data recording

The recorder now advances one physical source cursor and combines locations
in reductions. Row numbers indexed by grammar ID and the latest recorded
direct child replace token searches. Resolving unrecorded parents in
descending ID order also removes the repeated walks through long argument
and formal lists. Two backward passes handle enclosing expressions and
top-level comments, including reductions delayed by lookahead.

## Measurement

I used the supplied baseline release (SHA-256 `d38a2a1d36b9e6318b714f7c32d3a9b81b51722373901b64520de9a9c8559a45`),
this change on `0478928973918f9f4e396aab69a0be708826d97f` before commit
(`scripts/build.sh`, then `scripts/rt-home-db.sh --robigo-rt .robigo/bin/robigo`),
and `/usr/bin/Rscript` 4.6.2. I ran each in that order three times under
`LC_ALL=C.UTF-8`, then repeated the lines case under `LC_ALL=C` in each
round. The table gives median milliseconds of process CPU time (user plus
system) with startup and input generation excluded. The shared 12-CPU
host had a load average over 40 during these runs, so scheduling delays
made wall time particularly variable.

| Workload | Before | After | GNU R 4.6.2 | CPU speedup |
|---|---:|---:|---:|---:|
| 5,000 lines, C.UTF-8 | 5,447 | 33 | 69 | 165.1× |
| 5,000 lines, C | 6,141 | 32 | 67 | 191.9× |
| 2,000 statements on one line | 1,330 | 10 | 23 | 133.0× |
| 2,000 named arguments | 350 | 5 | 6 | 70.0× |
| 2,000 formals with defaults | 358 | 12 | 12 | 29.8× |
| 5,000 interleaved and 5,000 trailing comments | 12,187 | 40 | 69 | 304.7× |
| `source()` on the 5,000-line file | 5,617 | 298 | 255 | 18.8× |
| Parse 5,000 lines and call `getParseData()` | 5,686 | 106 | 74 | 53.6× |

The first, single-line and comment cases took 10,140 → 287, 3,155 → 42
and 26,278 → 71 ms median elapsed time respectively. All three binaries
returned 50,000 rows for the final case.

## Reproduction

Run this script under each binary in a fresh process for each locale.

```r
options(keep.parse.data = TRUE)
lines <- paste0("x <- ", seq_len(5000), " + 1L")
path <- tempfile(fileext = ".R")
writeLines(lines, path)
run <- function(label, code) {
    t <- proc.time()
    result <- force(code)
    elapsed <- proc.time() - t
    cat(label, elapsed[3L], sum(elapsed[1:2]), length(result), "\n")
}
p <- function(x) parse(text = x, keep.source = TRUE)
invisible(p(lines[1:10]))
run("lines", p(lines))
if (Sys.getenv("LC_ALL") != "C") {
    one <- paste(lines[1:2000], collapse = "; ")
    args <- paste0("a", seq_len(2000), "=1", collapse = ",")
    calltext <- paste0("f(", args, ")")
    formals <- paste0("function(", args, ") 1")
    comments <- c(rbind(rep("# note", 5000), lines), rep("# tail", 5000))
    run("single", p(one))
    run("args", p(calltext))
    run("formals", p(formals))
    run("comments", p(comments))
    run("source", source(path, keep.source = TRUE))
    run("getData", {
        e <- p(lines)
        rows <- nrow(getParseData(e))
        rows
    })
    cat("rows", rows, "\n")
}
unlink(path)
```

## Compatibility

The 59 inputs from `scripts/oracle-parse-data.R` gave byte-identical raw
output with GNU R 4.6.2 and the release binary under `ROBIGO_GC_MOVE=1`.
I compared all nine fields of 4,645 `getParseData()` rows across 22 inputs
in each locale and 105 additional comment placements in C.UTF-8. All rows
matched. The baseline and optimized binaries also produced the same
diagnostics. For a bare UTF-8 identifier in the C locale, both reject the
input and return no parse data. Their existing unsupported-locale message
differs from GNU R's invalid multibyte character error.
