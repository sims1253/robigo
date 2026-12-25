# GNU R resumes at the next byte after an empty gregexpr match or a
# single-byte escape. That byte can be inside a UTF-8 character.
print(tryCatch(gregexpr("", "\u00e9a", perl = TRUE), error = conditionMessage))
print(tryCatch(gsub("\\C", "-", "\u00e9a", perl = TRUE), error = conditionMessage))
print(tryCatch(strsplit("\u00e9a", "\\C", perl = TRUE), error = conditionMessage))
