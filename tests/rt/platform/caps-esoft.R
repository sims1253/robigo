# Capabilities and external software version builtins.

caps <- capabilities()
print(typeof(caps))
print(length(caps))
print(names(caps))
print(caps[c("iconv", "ICU", "long.double", "aqua", "libxml")])

print(.Internal(capabilitiesX11()))

esv <- extSoftVersion()
print(typeof(esv))
print(length(esv))
print(names(esv))
print(grepl("^glibc [0-9]+\\.[0-9]+", esv[["iconv"]]))
