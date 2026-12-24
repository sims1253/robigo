#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#[path = "common/db_tree.rs"]
mod db_tree;

/// The packages and how many variables their oracle databases hold.
// GNU R 4.6.2's (the oracle image's) counts, on purpose: a tripwire that
// fails a truncated or empty map on either side, PKG.lazyload's included;
// they move with the oracle image
const PACKAGES: [(&str, usize); 3] = [("base", 1179), ("compiler", 289), ("tools", 915)];

const SCRIPT: &str = concat!(
    include_str!("../../../scripts/lazyload-ck.R"),
    r#"
f <- Sys.getenv("RT_LAZYLOAD_FILE")
pkg <- Sys.getenv("RT_LAZYLOAD_PKG")
e <- new.env()
invisible(lazyLoad(f, envir = e))
map <- .Internal(unserializeFromConn(gzcon(file(paste0(f, ".rdx"), "rb")), NULL))
v <- names(map$variables)
cat("variables", length(v), setequal(ls(e, all.names = TRUE), v), "\n")
for (n in sort(ls(e, all.names = TRUE))) { x <- get(n, envir = e); cat(n, ck(x), ck(nz(x)), "\n") }
cat("loadable", pkg == "base" || tryCatch({ loadNamespace(pkg); TRUE }, error = function(e) FALSE), "\n")
cat("described", pkg == "base" || file.exists(file.path(R.home(), "library", pkg, "Meta", "package.rds")), "\n")
"#
);

#[test]
fn oracle_databases_lazy_load() {
    let Some(lib) = std::env::var_os("ROBIGO_ORACLE_LIBRARY") else {
        eprintln!("ROBIGO_ORACLE_LIBRARY is not set: skipped (scripts/rt-rdb-roundtrip.sh sets it)");
        return;
    };
    let lib = std::path::PathBuf::from(lib);
    // set but incomplete is a broken setup, never a skip
    for (pkg, _) in PACKAGES {
        for ext in ["rdb", "rdx", "lazyload"] {
            let f = lib.join(pkg).join("R").join(format!("{pkg}.{ext}"));
            assert!(
                f.is_file(),
                "ROBIGO_ORACLE_LIBRARY={} is set, but {} is missing: make the data with \
                 scripts/rt-rdb-roundtrip.sh --data-only {}",
                lib.display(),
                f.display(),
                lib.display()
            );
        }
    }
    let mut failures = Vec::new();
    for (pkg, count) in PACKAGES {
        let file = lib.join(pkg).join("R").join(pkg);
        let o = db_tree::without_modes(&mut db_tree::rt_command())
            .args(["--vanilla", "-e", SCRIPT])
            .env("RT_LAZYLOAD_FILE", &file)
            .env("RT_LAZYLOAD_PKG", pkg)
            .env("LC_ALL", "C")
            .env("R_DEFAULT_PACKAGES", "NULL")
            .env_remove("R_HOME")
            .env_remove("ROBIGO_RT_BOOT")
            .output()
            .unwrap_or_else(|e| panic!("running robigo-rt: {e}"));
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        assert!(o.status.success(), "{pkg}: robigo-rt failed: {out}{}", String::from_utf8_lossy(&o.stderr));
        let lines: Vec<Vec<&str>> = out.lines().map(|l| l.split_whitespace().collect()).collect();
        let head = lines.iter().find(|l| l.first() == Some(&"variables")).unwrap_or_else(|| {
            panic!(
                "the variables line (robigo-rt printed stdout:\n{out}\nstderr:\n{})",
                String::from_utf8_lossy(&o.stderr)
            )
        });
        assert_eq!(
            (head[1].parse::<usize>().ok(), head[2]),
            (Some(count), "TRUE"),
            "{pkg}: the .rdx's variables and the bindings lazyLoad made"
        );
        let loadable = lines.iter().any(|l| l.as_slice() == ["loadable", "TRUE"]);
        let described = lines.iter().any(|l| l.as_slice() == ["described", "TRUE"]);
        let expected_class = !loadable || !described;
        let ours: std::collections::BTreeMap<&str, (&str, &str, &str, &str)> =
            lines.iter().filter(|l| l.len() == 5).map(|l| (l[0], (l[1], l[2], l[3], l[4]))).collect();
        let gnur = std::fs::read_to_string(file.with_extension("lazyload")).unwrap();
        let (mut same, mut expected) = (0, 0);
        let mut seen = 0;
        for l in gnur.lines() {
            let g: Vec<&str> = l.split_whitespace().collect();
            let (name, full, norm) = (g[0], (g[1], g[2]), (g[3], g[4]));
            seen += 1;
            match ours.get(name) {
                None => failures.push(format!("{pkg}: {name}: not bound by robigo-rt")),
                Some(&(a, b, _, _)) if (a, b) == full => same += 1,
                // closures' environments aside, while a reason holds
                Some(&(_, _, c, d)) if (c, d) == norm && full != norm && expected_class => expected += 1,
                Some(_) => failures.push(format!(
                    "{pkg}: {name}: differs from GNU R's lazyLoad{}",
                    if expected_class {
                        ""
                    } else {
                        " (its namespace loads and the tree has Meta/package.rds: closures' environments must agree)"
                    }
                )),
            }
        }
        assert_eq!(seen, count, "{pkg}: GNU R's {pkg}.lazyload has {seen} variables, not {count}");
        eprintln!(
            "{pkg}: {same} the same, {expected} closures' environments aside \
             (namespace loads: {loadable}; Meta/package.rds: {described})"
        );
    }
    assert!(failures.is_empty(), "{} variable(s) differ:\n{}", failures.len(), failures.join("\n"));
}
