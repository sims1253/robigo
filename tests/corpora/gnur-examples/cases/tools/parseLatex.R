RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
library(tools)
### Name: parseLatex
### Title: Experimental Functions to Work with LaTeX Code
### Aliases: parseLatex deparseLatex latexToUtf8
### Keywords: utilities documentation

### ** Examples

latex <- parseLatex("fran\\c{c}ais", verbose = TRUE)
## IGNORE_RDIFF_BEGIN
deparseLatex(latexToUtf8(latex))
## IGNORE_RDIFF_END

deparseLatex(parseLatex("$t$"), math = c("\\eqn{", "}"))



