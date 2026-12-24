pub const DEFAULT_BUDGET_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub on: bool,
    pub loops: bool,
    pub closures: bool,
    pub eager: bool,
    pub verify: bool,
    pub trace: bool,
    pub report: bool,
    pub dump: bool,
    pub budget_bytes: usize,
    pub force_deopt_step: Option<usize>,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            on: true,
            loops: true,
            closures: true,
            eager: false,
            verify: false,
            trace: false,
            report: false,
            dump: false,
            budget_bytes: DEFAULT_BUDGET_BYTES,
            force_deopt_step: None,
        }
    }
}

fn parse_budget_bytes(raw: &str) -> Result<usize, String> {
    if raw.is_empty() {
        return Err("empty budget value".to_string());
    }
    let (digits, mult) = match raw.as_bytes().last().copied() {
        Some(b'k' | b'K') => (&raw[..raw.len() - 1], 1024usize),
        Some(b'm' | b'M') => (&raw[..raw.len() - 1], 1024 * 1024usize),
        _ => (raw, 1usize),
    };
    let n: usize = digits.parse().map_err(|_| format!("invalid budget '{raw}'"))?;
    let bytes = n.checked_mul(mult).ok_or_else(|| format!("budget overflow '{raw}'"))?;
    if bytes == 0 {
        return Err("budget must be > 0".to_string());
    }
    Ok(bytes)
}

impl Config {
    pub fn parse(jit: Option<&str>, opt: Option<&str>) -> Result<Config, String> {
        let on = match jit {
            Some("0") => false,
            Some("1") | Some("") | None => true,
            Some(other) => {
                return Err(format!("ROBIGO_JIT={other:?} is neither \"0\" nor \"1\""));
            }
        };
        let mut c = Config { on, loops: on, closures: on, ..Config::default() };
        for tok in opt.unwrap_or("").split(',').map(str::trim).filter(|t| !t.is_empty()) {
            let (sign, name) = match tok.as_bytes()[0] {
                b'-' => (Some(false), &tok[1..]),
                b'+' => (Some(true), &tok[1..]),
                _ => (None, tok),
            };
            match (sign, name) {
                (Some(v), "loops") => c.loops = v && on,
                (Some(v), "closures") => c.closures = v && on,
                (None, "eager") => c.eager = true,
                (None, "verify") => c.verify = true,
                (None, "trace") => c.trace = true,
                (None, "report") => c.report = true,
                (None, "dump") => c.dump = true,
                (None, s) if s.starts_with("budget=") => {
                    c.budget_bytes = parse_budget_bytes(&s["budget=".len()..])?;
                }
                (None, s) if s.starts_with("force_deopt=") => {
                    let raw = &s["force_deopt=".len()..];
                    let step: usize = raw.parse().map_err(|_| format!("invalid force_deopt '{raw}'"))?;
                    c.force_deopt_step = Some(step);
                }
                _ => {
                    return Err(format!(
                        "unknown token '{tok}' (known: -loops +loops -closures +closures eager verify trace report dump budget=N force_deopt=N)"
                    ));
                }
            }
        }
        Ok(c)
    }

    /// Read from the process environment (`ROBIGO_JIT`, `ROBIGO_JIT_OPT`).
    /// Exits with status 2 on an invalid token, matching `robigo-runtime`.
    pub fn from_env() -> Config {
        let jit = robigo_inputs::var("ROBIGO_JIT").ok();
        let opt = robigo_inputs::var("ROBIGO_JIT_OPT").ok();
        Config::parse(jit.as_deref(), opt.as_deref()).map(Config::for_build).unwrap_or_else(|e| {
            eprintln!("robigo: ROBIGO_JIT_OPT: {e}");
            std::process::exit(2);
        })
    }

    pub const fn for_build(self) -> Config {
        if super::COMPILED_IN { self } else { Config { on: false, loops: false, closures: false, ..self } }
    }

    pub const fn disabled() -> Config {
        Config {
            on: false,
            loops: false,
            closures: false,
            eager: false,
            verify: false,
            trace: false,
            report: false,
            dump: false,
            budget_bytes: DEFAULT_BUDGET_BYTES,
            force_deopt_step: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_defaults_and_tokens() {
        let d = Config::parse(None, None).unwrap();
        assert!(d.on && d.loops && d.closures && !d.eager && !d.verify && !d.trace && !d.report && !d.dump);

        let off = Config::parse(Some("0"), Some("+loops,report")).unwrap();
        assert!(!off.on && !off.loops && !off.closures && off.report);

        let custom = Config::parse(Some("1"), Some("-closures, eager, verify, trace, dump")).unwrap();
        assert!(
            custom.on
                && custom.loops
                && !custom.closures
                && custom.eager
                && custom.verify
                && custom.trace
                && custom.dump
        );

        let no_loops = Config::parse(None, Some("-loops,+closures")).unwrap();
        assert!(no_loops.on && !no_loops.loops && no_loops.closures);

        assert!(Config::parse(None, Some("eagre")).is_err());
        assert!(Config::parse(None, Some("-bogus")).is_err());
        assert!(Config::parse(Some("2"), None).is_err());

        let b1 = Config::parse(None, Some("budget=65536")).unwrap();
        assert_eq!(b1.budget_bytes, 65536);
        let b2 = Config::parse(None, Some("budget=4K")).unwrap();
        assert_eq!(b2.budget_bytes, 4096);
        let b3 = Config::parse(None, Some("budget=2M")).unwrap();
        assert_eq!(b3.budget_bytes, 2 * 1024 * 1024);
        assert!(Config::parse(None, Some("budget=0")).is_err());
        assert!(Config::parse(None, Some("budget=abc")).is_err());
    }
}
