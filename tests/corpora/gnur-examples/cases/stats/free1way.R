RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
### Name: free1way
### Title: Distribution-free Inference in a Stratified One-Way Layout
### Aliases: free1way free1way.formula free1way.table free1way.numeric
###   free1way.factor print.free1way coef.free1way vcov.free1way
###   logLik.free1way summary.free1way confint.free1way summary.MPLfree1way
###   confint.MPLfree1way
### Keywords: htest

### ** Examples
## No test: ##D 
##D 
##D ## Kruskal-Wallis test
##D kruskal.test(Ozone ~ Month, data = airquality)
##D kt <- free1way(Ozone ~ Month, data = airquality)
##D print(kt)
##D # log-odds ratios for comparison with control
##D coef(kt)
##D # Wald inference
##D summary(kt)
##D confint(kt, test = "Wald")
##D 
##D ## Friedman test
##D example(friedman.test, echo = FALSE)
##D me <- colnames(RoundingTimes)
##D d <- expand.grid(me = factor(me, labels = me, levels = me),
##D                  id = factor(seq_len(nrow(RoundingTimes))))
##D d$time <- c(t(RoundingTimes))
##D # global p-value identical
##D friedman.test(RoundingTimes)
##D ft <- free1way(time ~ me | id, data = d)
##D print(ft)
##D coef(ft)
##D # Wald inference
##D summary(ft)
##D confint(ft, test = "Wald")
##D 
##D ## McNemar test
##D ## paired binary observations
##D example(mcnemar.test, echo = FALSE)
##D # set-up data frame with survey outcomes for voters
##D s <- gl(2, 1, labels = dimnames(Performance)[[1L]])
##D survey <- gl(2, 1, labels = c("1st", "2nd"))
##D nvoters <- c(Performance)
##D x <- expand.grid(survey = survey, voter = factor(seq_len(sum(nvoters))))
##D x$performance <- c(rep(s[c(1, 1)], nvoters[1]), rep(s[c(2, 1)], nvoters[2]),
##D                    rep(s[c(1, 2)], nvoters[3]), rep(s[c(2, 2)], nvoters[4]))
##D # note that only those voters changing their minds are relevant
##D mcn <- free1way(xtabs(~ performance + survey + voter, data = x))
##D # same result as mcnemar.test w/o continuity correction
##D print(mcn)
##D # X^2 statistic
##D summary(mcn, test = "Permutation")$statistic^2
##D mcnemar.test(Performance, correct = FALSE)
##D # Wald inference
##D summary(mcn)
##D confint(mcn, test = "Wald")
##D 
##D ## Mantel-Haenszel test w/o continuity correction, 
##D ## Departments are blocks
##D mantelhaen.test(UCBAdmissions, correct = FALSE)
##D mh <- free1way(UCBAdmissions)
##D print(mh)
##D # common odds-ratio, with score interval
##D exp(coef(mh))
##D exp(confint(mh, test = "Rao"))
##D # looking at department-specific 
##D # confidence intervals for log-odds ratios 
##D # it seems Dept A is out of line
##D apply(UCBAdmissions, MARGIN = 3,  
##D       FUN = function(x) confint(free1way(as.table(x))))
##D 
##D ## Mantel-Haenszel test treats variables as
##D ## unordered, free1way allows ordered responses
##D example(mantelhaen.test, echo = FALSE)
##D # Does distribution of job satisfaction (ordered) depend on income
##D # in a stratified proportional odds model?
##D # Job Satisfaction is second in array but needs to be first
##D # for free1way to treat it as ordered response
##D ft <- free1way(aperm(Satisfaction, perm = c(2, 1, 3)))
##D summary(ft)
##D 
## End(No test)


