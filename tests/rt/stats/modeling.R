library(datasets)
library(stats)

# lm, formula, model.matrix, coef, residuals, fitted, predict, summary, anova, update
fit <- lm(mpg ~ wt + hp, data = mtcars)
cat("coef:", round(coef(fit), 6), "\n")
cat("r.squared:", round(summary(fit)$r.squared, 6), "\n")
cat("adj.r.squared:", round(summary(fit)$adj.r.squared, 6), "\n")
cat("resid_head:", round(residuals(fit)[1:3], 6), "\n")
cat("fitted_head:", round(fitted(fit)[1:3], 6), "\n")
nd <- data.frame(wt = c(2.5, 3.5), hp = c(110, 180))
cat("predict:", round(predict(fit, newdata = nd), 6), "\n")

mm <- model.matrix(~ wt * cyl, data = mtcars[1:5, ])
cat("mm_dim:", dim(mm), "\n")
cat("mm_colnames:", colnames(mm), "\n")
cat("mm_row1:", round(mm[1, ], 6), "\n")

f <- mpg ~ wt + hp
cat("formula_class:", class(f), "\n")
cat("update_formula:", deparse(update(f, . ~ . + disp)), "\n")

fit1 <- lm(mpg ~ wt, data = mtcars)
an <- anova(fit1, fit)
cat("anova_F:", round(an$F[2], 6), "\n")

# glm (binomial and poisson)
gfit <- glm(am ~ wt + hp, data = mtcars, family = binomial())
cat("glm_coef:", round(coef(gfit), 5), "\n")
cat("glm_pred:", round(predict(gfit, newdata = nd, type = "response"), 6), "\n")

# loess
lfit <- loess(mpg ~ wt, data = mtcars)
cat("loess_pred:", round(predict(lfit, newdata = data.frame(wt = c(2.5, 3.5))), 6), "\n")
