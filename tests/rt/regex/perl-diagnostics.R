# The error includes the original bytes of the pattern, even in a UTF-8 locale.
print(tryCatch(suppressWarnings(grepl("\xe9(", "a", perl = TRUE, useBytes = TRUE)),
               error = function(e) charToRaw(conditionMessage(e))))
# Infinite recursion at one subject position is diagnosed before exhausting
# the stack in GNU R.
print(tryCatch(grepl("(?R)?a", "a", perl = TRUE), warning = conditionMessage))
