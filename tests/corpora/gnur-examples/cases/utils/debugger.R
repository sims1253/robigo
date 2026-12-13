RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
### Name: debugger
### Title: Post-Mortem Debugging
### Aliases: debugger dump.frames limitedLabels
### Keywords: utilities error

### ** Examples

op <- options(error = dump.frames)

f <- function() {
    g <- function() stop("test dump.frames")
    g()
}
f()   # will generate a dump in object "last.dump"
str(last.dump)

options(op)  # reset (error = NULL)

## Not run: 
##D ### Example of debugger() interaction with 'last.dump'
##D 
##D > debugger()
##D Available environments had calls:
##D 1: f()
##D 2: g()
##D 3: stop("test dump.frames")
##D 
##D Enter an environment number, or 0 to exit
##D Selection: 1
##D Browsing in the environment with call:
##D    f()
##D Called from: debugger.look(ind)
##D Browse[1]> ls()
##D [1] "g"
##D Browse[1]> g
##D function() stop("test dump.frames")
##D <environment: 759818>
##D Browse[1]>
##D Available environments had calls:
##D 1: f()
##D 2: g()
##D 3: stop("test dump.frames")
##D 
##D Enter an environment number, or 0 to exit
##D Selection: 0
## End(Not run)

## Not run: 
##D ## A possible setting for non-interactive sessions
##D options(error = quote({dump.frames(to.file = TRUE); q(status = 1)}))
##D f()   # will generate a dump on file "last.dump.rda" and exit
##D ## then, in another R session
##D load("last.dump.rda")
##D debugger()
## End(Not run)


