RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
### Name: clip
### Title: Set Clipping Region
### Aliases: clip
### Keywords: dplot iplot

### ** Examples

x <- rnorm(1000)
hist(x, xlim = c(-4,4))
usr <- par("usr")
clip(usr[1], -2, usr[3], usr[4])
hist(x, col = 'red', add = TRUE)
clip(2, usr[2], usr[3], usr[4])
hist(x, col = 'blue', add = TRUE)
do.call("clip", as.list(usr))  # reset to plot region



