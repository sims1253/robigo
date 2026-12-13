RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
### Name: Rtangle
### Title: R Driver for Stangle
### Aliases: Rtangle RtangleSetup RtangleRuncode RtangleWritedoc
###   RtangleFinish RtangleOptions
### Keywords: utilities

### ** Examples

## Don't show: 
oldwd <- setwd(tempdir()) # outputs from Stangle()
## End(Don't show)
## A simple Rnw file
nmRnw <- "example-1.Rnw"
exfile <- system.file("Sweave", nmRnw, package = "utils")
file.show(exfile)

## Tangle the file in the current working directory with default options
Stangle(exfile)

## View the generated R script
nmR <- sub("Rnw$", "R", nmRnw) # default R output file name
## No test: 
##D file.show(nmR)
## End(No test)
## Don't show: 
stopifnot(file.rename(nmR, sub(".R$", "-default.R", nmR)))
## End(Don't show)
## Reduce spacing between code chunks to a single blank line
Stangle(exfile, chunk.sep = "\n")
## No test: 
##D file.show(nmR)
## End(No test)
## Don't show: 
stopifnot(file.rename(nmR, sub(".R$", "-single.R", nmR)))
## End(Don't show)
## Repeat with custom annotations
my.Ann <- function(options, chunk, output) {
    cat("### chunk #", options$chunknr, ": ",
        options$label %||% .RtangleCodeLabel(chunk),
        if (!options$eval) " (eval = FALSE)", "\n",
        file = output, sep = "")
}
Stangle(exfile, annotate = my.Ann, chunk.sep = "\n")
## No test: 
##D file.show(nmR)
## End(No test)
## Don't show: 
stopifnot(file.rename(nmR, sub(".R$", "-myAnn.R", nmR)))
## End(Don't show)

## Options taking their values from objects for weaving
## purposes instead use their default value, with a warning,
## on tangling
nmRnw <- "example-2.Rnw"
exfile <- system.file("Sweave", nmRnw, package = "utils")
file.show(exfile)
Stangle(exfile)
## No test: 
##D file.show(sub("Rnw$", "R", nmRnw))
## End(No test)


## More advanced example with finer control of output
nmRnw <- "example-3.Rnw"
exfile <- system.file("Sweave", nmRnw, package = "utils")
file.show(exfile)
Stangle(exfile)

## Note in the R script: chunk #1 commented out; invalid R
## code in chunks #2, #4 and #5 extracted verbatim; no
## separator between chunks #2 and #3; last chunk left out
## of the script
nmR <- sub("Rnw$", "R", nmRnw)
## No test: 
##D file.show(nmR)
## End(No test)

## The effect of 'chunk.sep=FALSE' in chunk #3 is more
## interesting without the annotations
Stangle(exfile, annotate = FALSE, chunk.sep = "\n")
## No test: 
##D file.show(nmR)
## End(No test)
## Don't show: 
stopifnot(file.rename(nmR, sub(".R$", "-noAnn.R", nmR)))
## End(Don't show)
## With 'drop.evalFALSE = TRUE', unevaluated chunks are
## entirely dropped from the tangled script
Stangle(exfile, annotate = FALSE, drop.evalFALSE = TRUE)
## No test: 
##D file.show(nmR)
## End(No test)
## Don't show: 
stopifnot(file.rename(nmR, sub(".R$", "-noAnn-noF.R", nmR)))
## End(Don't show)
## Tangling with 'split=TRUE' extracts the shell script in
## chunk #4 to a file 'hello.sh', and the text file in
## chunk #5 to a file 'README'
Stangle(exfile, split = TRUE, annotate = FALSE)
file.show("hello.sh")
file.show("README")

## Don't show: 
setwd(oldwd)
## End(Don't show)



