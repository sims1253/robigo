RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
### Name: screeplot
### Title: Scree Plots
### Aliases: screeplot screeplot.default
### Keywords: multivariate hplot

### ** Examples

require(graphics)

## The variances of the variables in the
## USArrests data vary by orders of magnitude, so scaling is appropriate
(pc.cr <- princomp(USArrests, cor = TRUE))  # inappropriate
screeplot(pc.cr)

fit <- princomp(covmat = Harman74.cor)
screeplot(fit)
screeplot(fit, npcs = 24, type = "lines")



