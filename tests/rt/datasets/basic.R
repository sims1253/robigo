library(datasets)
library(utils)

cat("iris:", nrow(iris), ncol(iris), paste(names(iris), collapse = ","), "\n")
cat("iris levels:", paste(levels(iris$Species), collapse = ","), "\n")
cat("iris[1,1]:", iris[1, 1], "\n")

cat("mtcars:", nrow(mtcars), ncol(mtcars), mtcars["Mazda RX4", "mpg"], "\n")

cat("AirPassengers:", paste(class(AirPassengers), collapse = ","),
    paste(attr(AirPassengers, "tsp"), collapse = ","),
    length(AirPassengers), paste(AirPassengers[1:4], collapse = ","), "\n")

morley_path <- system.file("data", "morley.tab", package = "datasets")
cat("morley.tab exists:", nzchar(morley_path) && file.exists(morley_path), "\n")
m <- read.table(morley_path, header = TRUE)
cat("morley:", nrow(m), ncol(m), paste(names(m), collapse = ","), "\n")

d <- data(package = "datasets")
items <- d$results[, "Item"]
cat("data() count > 90:", length(items) > 90, "\n")
cat("data() has iris/mtcars:", all(c("iris", "mtcars", "AirPassengers") %in% items), "\n")
