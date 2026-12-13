RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
### Name: LifeCycleSavings
### Title: Intercountry Life-Cycle Savings Data
### Aliases: LifeCycleSavings
### Keywords: datasets

### ** Examples

require(stats); require(graphics)
pairs(LifeCycleSavings, panel = panel.smooth,
      main = "LifeCycleSavings data")
fm1 <- lm(sr ~ pop15 + pop75 + dpi + ddpi, data = LifeCycleSavings)
summary(fm1)

## recreate pre-4.6 dataset with a misspelled row name
idx <- which(row.names(LifeCycleSavings) == "Guatemala")
stopifnot(length(idx) == 1)
LCS <- LifeCycleSavings; row.names(LCS)[idx] <- "Guatamala" # sic!



