RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
### Name: plot.data.frame
### Title: Plot Method for Data Frames
### Aliases: plot.data.frame
### Keywords: hplot methods

### ** Examples

plot(OrchardSprays[1], method = "jitter")
plot(OrchardSprays[c(4,1)])
plot(OrchardSprays)
plot(OrchardSprays, decrease ~ treatment)

plot(iris)
plot(iris[5:4])
plot(women)



