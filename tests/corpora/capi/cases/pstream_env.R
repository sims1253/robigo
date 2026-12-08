dyn.load("pstream_env.so")

# CAR of an unhashed environment is its frame
e <- new.env(hash = FALSE)
assign("a", 1, envir = e); assign("b", 2, envir = e)
print(.Call("pe_frame", e))
print(.Call("pe_frame", new.env(hash = FALSE)))

# SETCDR of an environment sets its enclosure
p <- new.env(); assign("z", 42, envir = p)
f <- new.env()
print(identical(.Call("pe_set_enclos", f, p), p))
print(get("z", envir = f))

# R_tryEvalSilent: no message on error
print(.Call("pe_try", quote(1 + 1), globalenv()))
print(.Call("pe_try", quote(stop("boom")), globalenv()))
print(.Call("pe_try", quote(log(-1)), globalenv()))

# R_getAttributes is attributes()
print(.Call("pe_attributes", structure(1:3, names = c("a", "b", "c"), foo = "bar")))
print(.Call("pe_attributes", 1:3))
print(.Call("pe_attributes", factor("u")))
