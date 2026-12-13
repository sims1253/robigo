RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
### Name: SweaveGetSourceName
### Title: File Processed by Sweave or Stangle
### Aliases: SweaveGetSourceName
### Keywords: utilities

### ** Examples

nmRnw <- "example-4.Rnw"
exfile <- system.file("Sweave", nmRnw, package = "utils")
file.show(exfile)

## Sweave the file in a separate process using 'R CMD Sweave'
tools::Rcmd(c("Sweave", "--encoding=UTF-8", shQuote(exfile)))

## View the LaTeX file, including the 'exfile' path
nmtex <- sub("Rnw$", "tex", nmRnw)
## IGNORE_RDIFF_BEGIN
file.show(nmtex)
## IGNORE_RDIFF_END

## Stangle was called from within Sweave in the file
nmR <- sub("Rnw$", "R", nmRnw) # default R output file name
## IGNORE_RDIFF_BEGIN
file.show(nmR)
## IGNORE_RDIFF_END

## Also supported but less convenient here: Sweave via 'Rscript -e'
Rscript <- file.path(R.home("bin"), "Rscript")
expr <- sprintf("Sweave('%s', encoding = 'UTF-8')", exfile)
system2(Rscript, c("-e", shQuote(expr)))
## No test: 
##D file.show(nmtex)
## End(No test)
## No test: 
##D file.show(nmR)
## End(No test)

## Not supported: SweaveGetSourceName() called from tools::R()
try(tools::R(Sweave, list(exfile, encoding = "UTF-8")))

## Do not use the function interactively
## Not run: SweaveGetSourceName()

## Cleanup
unlink(c(nmtex, nmR))



