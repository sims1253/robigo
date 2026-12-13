RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
### Name: power.free1way.test
### Title: Power Calculations in Distribution-free Stratified One-Way
###   Layouts
### Aliases: rfree1way power.free1way.test
### Keywords: htest

### ** Examples
## No test: ##D 
##D 
##D ## make example reproducible
##D set.seed(29)
##D 
##D ## sample from proportional odds model with 1:2 allocation
##D ## based on odds ratio of 3, with sample sizes (15, 30)
##D x <- rfree1way(n = 15, delta = log(3), alloc_ratio = 2)
##D 
##D # Wilcoxon-Mann-Whitney rank sum test via classical stats interface
##D wilcox.test(y ~ groups, data = x, exact = FALSE, correct = FALSE)$p.value
##D 
##D # Identical p-value obtained from a proportional-odds model 
##D summary(free1way(y ~ groups, data = x), test = "Permutation")$p.value
##D 
##D # approximate power for this test
##D power.free1way.test(n = 15, delta = log(3), alloc_ratio = 2)
##D 
## End(No test)


