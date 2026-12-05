# libcurlVersion(), url("file://..."), loopback HTTP url()/readChar/gzcon/curlDownload
options(internet.info = 2L)

cv <- libcurlVersion()
cat("curlVersion is char:", is.character(cv), "len:", length(cv), "nonempty:", nzchar(cv), "\n")
cat("has ssl_version:", !is.null(attr(cv, "ssl_version")), "\n")
cat("has protocols:", "http" %in% attr(cv, "protocols"), "\n")

tf <- tempfile()
writeLines(c("url line 1", "url line 2"), tf)
u <- url(paste0("file://", tf), open = "r")
cat("url file class:", paste(class(u), collapse = ","), "\n")
cat("url file lines:", paste(readLines(u), collapse = "|"), "\n")
close(u)
invisible(file.remove(tf))

# Loopback HTTP server for url(), readChar(url()), gzcon(url()), download.file(method="libcurl")
py <- paste(
    "import gzip, http.server, socketserver",
    "class H(http.server.BaseHTTPRequestHandler):",
    "    def log_message(self, *a): pass",
    "    def do_GET(self):",
    "        if self.path == '/gz':",
    "            body = gzip.compress(b'hello-gz-url')",
    "        else:",
    "            body = b'hello-http\\nline2\\n'",
    "        self.send_response(200)",
    "        self.send_header('Content-Length', str(len(body)))",
    "        self.end_headers()",
    "        self.wfile.write(body)",
    "srv = socketserver.TCPServer(('127.0.0.1', 0), H)",
    "print(srv.server_address[1], flush=True)",
    "for _ in range(4): srv.handle_request()",
    "srv.server_close()",
    sep = "\n"
)
py_file <- tempfile(fileext = ".py")
writeLines(py, py_file)
srv_pipe <- pipe(paste("python3", shQuote(py_file)), "r")
port <- trimws(readLines(srv_pipe, n = 1))
stopifnot(nzchar(port))
base_url <- paste0("http://127.0.0.1:", port)

# 1. url() + readLines
u1 <- url(paste0(base_url, "/plain"), open = "r")
cat("http readLines:", paste(readLines(u1), collapse = "|"), "\n")
close(u1)

# 2. readChar(url(...), 5) (implicit open_with_mode)
u2 <- url(paste0(base_url, "/plain"))
cat("http readChar:", readChar(u2, 5), "\n")
close(u2)

# 3. gzcon(url(...))
u3 <- gzcon(url(paste0(base_url, "/gz"), open = "rb"))
cat("http gzcon:", rawToChar(readBin(u3, "raw", 32)), "\n")
close(u3)

# 4. .Internal(curlDownload(...)) (utils::download.file is not loaded under R_DEFAULT_PACKAGES=NULL)
dest <- tempfile()
st <- .Internal(curlDownload(paste0(base_url, "/plain"), dest, TRUE, "wb", TRUE, NULL))
cat("download status:", st, "content:", paste(readLines(dest), collapse = "|"), "\n")

close(srv_pipe)
invisible(file.remove(dest))
invisible(file.remove(py_file))
