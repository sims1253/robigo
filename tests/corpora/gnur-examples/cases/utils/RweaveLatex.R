RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
### Name: RweaveLatex
### Title: R/LaTeX Driver for Sweave
### Aliases: RweaveLatex RweaveLatexSetup makeRweaveLatexCodeRunner
###   RweaveLatexWritedoc RweaveLatexFinish RweaveLatexOptions
### Keywords: utilities

### ** Examples

## Don't show: 
oldwd <- setwd(tempdir()) # outputs from Sweave()
## End(Don't show)
## A simple Rnw file
nmRnw <- "example-1.Rnw"
exfile <- system.file("Sweave", nmRnw, package = "utils")
file.show(exfile)

## Weave the file in the current working directory
Sweave(exfile) -> nmtex
file.show(nmtex)


## Logical and numeric options may take their values from objects
## defined in earlier code chunks, e.g., 'eval=hasfoo'
nmRnw <- "example-2.Rnw"
exfile <- system.file("Sweave", nmRnw, package = "utils")
file.show(exfile)
Sweave(exfile) |> file.show()

## View the generated plot in the default PDF viewer
nmpdf <- sub("[.]Rnw$", "-boxplot.pdf", nmRnw)
stopifnot(file.exists(nmpdf))
if (interactive()) system2(getOption("pdfviewer"), nmpdf)

## Don't show: 
setwd(oldwd)
## End(Don't show)



