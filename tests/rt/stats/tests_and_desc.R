library(datasets)
library(stats)

# descriptive stats: median, sd, var, cor, cov, quantile
x <- c(2.1, 4.5, 3.3, 8.7, 5.2, 6.1, 7.4, 1.9, 9.0, 4.8)
y <- c(1.8, 4.1, 3.9, 8.2, 5.5, 5.9, 7.0, 2.3, 8.6, 5.0)
cat("median:", median(x), "\n")
cat("sd:", round(sd(x), 6), "\n")
cat("var:", round(var(x), 6), "\n")
cat("cor:", round(cor(x, y), 6), "\n")
cat("cov:", round(cov(x, y), 6), "\n")
cat("quantile:", round(quantile(x, probs = c(0, 0.25, 0.5, 0.75, 1)), 6), "\n")

# t.test
tt <- t.test(x, y, paired = TRUE)
cat("ttest_stat:", round(tt$statistic, 6), "p:", round(tt$p.value, 6), "\n")

# density
d <- density(x, n = 16)
cat("density_bw:", round(d$bw, 6), "y_head:", round(d$y[1:4], 6), "\n")

# hclust
hc <- hclust(dist(mtcars[1:6, c("mpg", "wt")]))
cat("hclust_order:", hc$order, "\n")
cat("hclust_height:", round(hc$height, 6), "\n")

# kmeans (deterministic seed)
set.seed(42)
km <- kmeans(iris[, 1:4], centers = 3, nstart = 5)
cat("kmeans_sizes:", sort(km$size), "\n")
cat("kmeans_totss:", round(km$totss, 6), "\n")
