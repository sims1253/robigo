library(datasets)
library(stats)

# ts, window, acf, arima
s <- ts(1:24, start = c(2020, 1), frequency = 4)
cat("ts_tsp:", tsp(s), "\n")
cat("ts_window:", as.numeric(window(s, start = c(2021, 1), end = c(2021, 4))), "\n")

a <- acf(AirPassengers, lag.max = 4, plot = FALSE)
cat("acf:", round(as.numeric(a$acf), 6), "\n")

ar <- arima(lh, order = c(1, 0, 0))
cat("arima_coef:", round(coef(ar), 6), "\n")
cat("arima_loglik:", round(ar$loglik, 6), "\n")

# fft
z <- fft(c(1, 2, 3, 4))
cat("fft_re:", round(Re(z), 6), "\n")
cat("fft_im:", round(Im(z), 6), "\n")

# optim, optimize, uniroot, integrate
opt <- optim(c(0, 0), function(p) (p[1] - 3)^2 + (p[2] + 2)^2, method = "BFGS")
cat("optim_par:", round(opt$par, 6), "val:", round(opt$value, 6), "\n")

opt1 <- optimize(function(x) (x - 1.5)^2 + 2, interval = c(-5, 5))
cat("optimize:", round(opt1$minimum, 6), round(opt1$objective, 6), "\n")

ur <- uniroot(function(x) x^2 - 2, c(0, 2))
cat("uniroot:", round(ur$root, 6), "\n")

ig <- integrate(sin, 0, pi)
cat("integrate:", round(ig$value, 6), "\n")

# distributions via stats
cat("pnorm:", round(pnorm(1.96), 6), "\n")
cat("qnorm:", round(qnorm(0.975), 6), "\n")
set.seed(123)
cat("rnorm:", round(rnorm(3), 6), "\n")
