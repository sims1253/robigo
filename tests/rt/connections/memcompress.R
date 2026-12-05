# memCompress / memDecompress across all codecs including zstd

msg <- paste(rep("The quick brown fox jumps over the lazy dog. ", 20), collapse = "")
raw_msg <- charToRaw(msg)

for (codec in c("none", "gzip", "bzip2", "xz", "zstd")) {
    comp <- memCompress(raw_msg, type = codec)
    decomp <- memDecompress(comp, type = codec)
    cat(codec, "roundtrip:", identical(decomp, raw_msg), "\n")
    if (codec != "none") {
        auto <- memDecompress(comp, type = "unknown")
        cat(codec, "auto:", identical(auto, raw_msg), "\n")
    }
}

# Character input convenience + exact gzip bytes match GNU R 4.6.2 (libdeflate level 6)
c_gz <- memCompress("hello world", type = "gzip")
cat("gzip bytes:", as.integer(c_gz), "\n")
cat("char roundtrip:", memDecompress(c_gz, type = "gzip", asChar = TRUE), "\n")

# Attributes preserved for type = "none"
x_attr <- structure(charToRaw("abc"), tag = "keep")
cat("none compress attr:", attr(memCompress(x_attr, "none"), "tag"), "\n")
cat("none decompress attr:", attr(memDecompress(x_attr, "none"), "tag"), "\n")

# False-positive bzip2 magic guard (BZh9 without block/EOS magic)
w_bz <- NULL
res_bz <- withCallingHandlers(
    memDecompress(charToRaw("BZh9notbz2data"), "unknown"),
    warning = function(w) { w_bz <<- conditionMessage(w); invokeRestart("muffleWarning") }
)
cat("false bz2 warn:", w_bz, "len:", length(res_bz), "\n")
