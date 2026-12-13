RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
### Name: make.packages.html
### Title: Update HTML Package List
### Aliases: make.packages.html
### Keywords: utilities

### ** Examples
## Not run: 
##D make.packages.html()
##D # this can be slow for large numbers of installed packages.
## End(Not run)
if(interactive()) # typically fast and quiet
  make.packages.html(lib.loc = .Library, verbose=FALSE)



