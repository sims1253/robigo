# serverSocket, socketConnection, socketAccept, socketSelect, socketTimeout

# Find an available port in the high range
port <- 18923L
srv <- NULL
for (p in seq.int(18923L, 18999L)) {
    srv <- tryCatch(serverSocket(p), error = function(e) NULL)
    if (!is.null(srv)) {
        port <- p
        break
    }
}
stopifnot(!is.null(srv))

# Client connects (non-blocking) to serverSocket
cli <- socketConnection("127.0.0.1", port = port, server = FALSE, blocking = FALSE, open = "r+b", timeout = 5)
# Wait for server socket to become readable (incoming connection)
sel_srv <- socketSelect(list(srv), timeout = 5)
cat("server readable:", sel_srv, "\n")

acc <- socketAccept(srv, blocking = TRUE, open = "r+b", timeout = 5)
old_to <- socketTimeout(acc, 10L)
cat("old timeout:", old_to, "new timeout:", socketTimeout(acc, -1L), "\n")

writeBin(charToRaw("ping"), cli)
sel_acc <- socketSelect(list(acc), timeout = 5)
cat("acc readable:", sel_acc, "\n")
got <- readBin(acc, "raw", 4)
cat("server got:", rawToChar(got), "\n")

writeBin(charToRaw("pong"), acc)
sel_cli <- socketSelect(list(cli), timeout = 5)
cat("cli readable:", sel_cli, "\n")
got2 <- readBin(cli, "raw", 4)
cat("client got:", rawToChar(got2), "\n")

close(acc)
close(cli)

# Duplex check: open = "rb" still allows writing and reading
cli_rb <- socketConnection("127.0.0.1", port = port, server = FALSE, blocking = TRUE, open = "rb", timeout = 5)
acc_wb <- socketAccept(srv, blocking = TRUE, open = "wb", timeout = 5)
writeBin(charToRaw("dx"), cli_rb)
cat("duplex rb->wb:", rawToChar(readBin(acc_wb, "raw", 2)), "\n")
close(acc_wb)
close(cli_rb)
close(srv)
