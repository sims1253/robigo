RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
### Name: ppplot
### Title: Probability-probability Plots
### Aliases: ppplot
### Keywords: hplot distribution

### ** Examples
## No test: ##D 
##D 
##D ## make example reproducible
##D set.seed(29)
##D 
##D ## well-fitting logistic model
##D nd <- data.frame(groups = gl(2, 50, labels = paste0("G", 1:2)))
##D nd$y <- rlogis(nrow(nd), location = c(0, 2)[nd$groups])
##D with(with(nd, split(y, groups)),
##D      ppplot(G1, G2, conf.level = .95,
##D             conf.args = list(link = "logit", type = "Wald", col = 2)))
##D # with appropriate Wilcoxon test and log-odds ratio
##D coef(ft <- free1way(y ~ groups, data = nd))
##D # the model-based probability-probability curve
##D prb <- 1:99 / 100
##D points(prb,  plogis(qlogis(prb) - coef(ft)), pch = 3)
##D 
##D ## the corresponding model-based receiver operating characteristic (ROC)
##D ## curve, see Sewak and Hothorn (2023)
##D plot(prb,  plogis(qlogis(1 - prb) - coef(ft), lower.tail = FALSE),
##D      xlab = "1 - Specificity", ylab = "Sensitivity", type = "l", 
##D      main = "ROC Curve")
##D abline(a = 0, b = 1, col = "lightgrey")
##D # with confidence band
##D lines(prb, plogis(qlogis(1 - prb) - confint(ft, test = "Rao")[1], 
##D       lower.tail = FALSE), lty = 3)
##D lines(prb, plogis(qlogis(1 - prb) - confint(ft, test = "Rao")[2], 
##D       lower.tail = FALSE), lty = 3)
##D # and corresponding area under the ROC curve (AUC)
##D # with score confidence interval
##D coef(ft, what = "AUC")
##D confint(ft, test = "Rao", what = "AUC")
##D 
##D ## ill-fitting normal model
##D nd$y <- rnorm(nrow(nd), mean = c(0, .5)[nd$groups], sd = c(1, 1.5)[nd$groups])
##D with(with(nd, split(y, groups)),
##D      ppplot(G1, G2, conf.level = .95,
##D             conf.args = list(link = "probit", type = "Wald", col = 2)))
##D # inappropriate probit model
##D coef(free1way(y ~ groups, data = nd, link = "probit"))
##D 
## End(No test)


