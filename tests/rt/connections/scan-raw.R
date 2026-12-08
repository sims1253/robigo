# scan() with a raw `what`: scan.c's strtoraw and extractItem(RAWSXP)
scan(text = "00 01 ff FF 7f a0", what = raw(), quiet = TRUE)
scan(text = "  0a,\t1B,", what = raw(), sep = ",", quiet = TRUE)
# NA strings and empty items read as 00; a single digit is 00
scan(text = "NA,,ab,c", what = raw(), sep = ",", quiet = TRUE)
scan(text = "zz 10", what = raw(), na.strings = "zz", quiet = TRUE)
scan(text = "1 2", what = raw(), quiet = TRUE)
# in a list of columns
scan(text = "x 0f\ny f0", what = list("", raw()), quiet = TRUE)
# what is not two hex digits after white space
tryCatch(scan(text = "123", what = raw(), quiet = TRUE), error = conditionMessage)
tryCatch(scan(text = "1g", what = raw(), quiet = TRUE), error = conditionMessage)
tryCatch(scan(text = "0x10", what = raw(), quiet = TRUE), error = conditionMessage)
scan(text = "", what = raw(), quiet = TRUE)
scan(text = "41 42", what = raw())
