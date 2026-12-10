# G4 R1: Sys.setlocale for R CMD INSTALL, per isolate (2026-12-09)

Track R1 (`docs/briefs/g4-packages.md`). `R CMD INSTALL` from a session
started in a locale other than C or C.UTF-8 stopped at
`.install_packages`' `Sys.setlocale("LC_COLLATE", "C")`: robigo-rt refused
any change between locales that were not both C-like. #1240's front-end
test sets `LC_ALL=C.UTF-8` to get past it.

## What changed

- `bin/R`'s `INSTALL` arm sets `LC_COLLATE=C` and `R_DEFAULT_PACKAGES=`,
  and its `SHLIB` arm sets `R_DEFAULT_PACKAGES=NULL`. These are the
  environments of `src/scripts/INSTALL` and `src/scripts/SHLIB`.
- Scollate's collator is the isolate's, behind one handle,
  `text::Scollator`, which every caller uses in place of the
  `(locale, icu_override, custom collator)` triple it used to thread
  through. `Locale::collation` (`Unset` until decided) is decided inside
  the first `Scollator::cmp` after startup or a reset, which is when
  util.c's `Scollate` decides: never at startup, and not in an operation
  that makes no call (numbers, one string, the same CHARSXP behind `scmp`'s
  or a relop's identity test; `orderVector1`'s string sort does call it
  for ties, as `rank(c("a", "a"))` shows). The decision reads the
  environment's `LC_ALL`, `LC_COLLATE` and `R_ICU_LOCALE` again each time,
  and the session's `LC_COLLATE` name. It used to be a process `OnceLock`.
- With no collator, GNU R calls `strcoll` in the session's `LC_COLLATE`.
  That is `strcmp` in C and C.UTF-8 (`Collation::C`). In another locale
  (the environment's `LC_ALL` or `R_ICU_LOCALE` is "C" while the name is,
  say, en_US.UTF-8, or `icuSetCollate(locale = "none")`) robigo-rt now
  calls the C library's `strcoll_l` in that locale (`Collation::Strcoll`,
  `clib::CollateLocale`) without setting the process's locale; it used to
  compare bytes. `icuSetCollate(locale = "ASCII")` stays `strcmp`
  (`collationLocaleSet` 2).
- `sortVector` (a factor's levels, the C API's `sortVector`) raises
  Scollate's error after the sort, as `sort` does; it used to fall back to
  comparing bytes.
- A composite name (`LC_CTYPE=...;LC_COLLATE=...`) for one category is
  refused as glibc's `setlocale` refuses it, so `Sys.setlocale("LC_ALL",
  <composite>)` gives "" and GNU R's warning.
- `do_setlocale` ports `resetICUcollator(!strcmp(l, "C"))`: for
  `LC_COLLATE` always, and for `LC_ALL` when `LC_CTYPE` was set. It also
  ports `R_check_locale`'s codeset (`clib::ctype_codeset`, glibc's
  `nl_langinfo_l(CODESET)` of the new name), so R's UTF-8 switch follows
  `LC_CTYPE`. robigo-rt keeps no cached recodings
  (`invalidate_cached_recodings` has nothing to drop): each `iconv`
  conversion opens its own.
- Interim rule: a change is modelled when the name stays the same, when
  the new name is C-like (C, POSIX, C.UTF-8), or when it is the name the
  session started with for that category (`Cx::startup_locale_name`). Any
  other change is still refused as not implemented. PR 2 (process locale)
  replaces the rule with whatever the host honours.

## Verification

- `tests/rt/platform/setlocale-collate.R` (C.UTF-8) and
  `setlocale-collate-c.R` (`LC_ALL=C`) are recorded with GNU R 4.6.2. They
  check sort and `icuGetCollate()` before, under and after `LC_COLLATE`
  "C" and `LC_ALL` "C", R's UTF-8 switch, that a failed `LC_ALL` keeps
  `icuSetCollate`'s collator while a failed `LC_COLLATE` resets it, that
  the environment (`LC_ALL=C`, `R_ICU_LOCALE=C`) is read again after a
  reset, a factor's levels (`sortVector`) under `icuSetCollate`, and
  `list.files` / `dir` as the first comparison after a reset.
- `setlocale-first-compare.R` pins when the decision is made: the
  environment's `LC_ALL=C` set before the session's first comparison
  counts, and eight operations that make no `Scollate` call (`list.dirs`
  of one directory twice among them) leave ICU unused until `rank`'s
  ties, which do.
- `setlocale-en-us.R` also sorts, and takes a factor's levels, with no
  collator in en_US.UTF-8, over a, b and c only, whose order every
  locale's `strcoll` shares, so the recording reads none of the C.UTF-8
  data behind the fixture. It cannot tell `strcoll_l` from a byte compare.
- `front_end::icu_none_collates_with_strcoll` does: with the machine's real
  en_US.UTF-8, `icuSetCollate(locale = "none")` sorts `"a" "A" "b" "B"`,
  as GNU R 4.6.2 does with `localedef`'s en_US.UTF-8 (bytes give the
  capitals first). It skips, saying so on stderr, on a machine without
  en_US.UTF-8 data, and CI's `test` job is such a machine: the
  `image_rust` container has only C, C.utf8 and POSIX and no
  `/usr/share/i18n`, so there the test passes without running. No recorded
  case tests the strcoll order either; until the follow-up below, it is
  checked on developer machines only.
- `front_end::sort_vector_raises_a_collation_refusal`: sortVector raises
  the refusal under `R_ICU_LOCALE=de`; removing the raise fails it.
- `front_end::sort_vector_stops_at_the_first_refusal`: sortVector is GNU
  R's `isUnsorted` then `ssort2` (`sort::ssort2_positions`), which stops
  at Scollate's first error. A comparison that answered "equal" for only
  the failing pairs made Rust's `sort_by` panic (not a total order) once
  one string among more than twenty was refused (not in FCD form).
- `tests/rt/platform/setlocale-en-us.R` covers a session started in
  en_US.UTF-8, through the new `glibc-locpath` fixtures
  (`scripts/locale-path.sh`, docs/verification.md "Locale fixtures").
- `front_end::r_cmd_install_runs_in_an_en_us_session` runs `CMD INSTALL`
  from that session under `LANG` and under `LC_ALL`. The package records
  at install time what GNU R 4.6.2 gives there (the environment's
  `LC_COLLATE` "C", the session's collation, `R_DEFAULT_PACKAGES` ""),
  which pins the front end's environment, then loads and sorts before and
  after `Sys.setlocale("LC_COLLATE", "C")`, which fails with the old rule.

## Gap left for PR 2: native code sees the process's C locale

robigo-rt never calls `setlocale(3)`, so the process locale stays "C"
whatever the session's names are. Native code that calls the C library's
locale-dependent functions therefore converts and classifies as ASCII. A
scan of the 474 source tarballs in the package suite's snapshot
(`src/` and `inst/include/`, for `mbstowcs`, `wcstombs`, `mbrtowc`,
`MB_CUR_MAX`, `nl_langinfo`, `strcoll`, `wcscoll`, `isw*` and `tow*`)
finds 17 that call them: BH, Cairo, Matrix, RSQLite, Rcpp, curl, fansi,
httpuv, pak, rdtools, readxl, reticulate, rgl, sourcetools, stringi, tzdb
and uuid.

- Rcpp 1.1.2 `inst/include/Rcpp/internal/wrap.h:45` and `:51` turn a
  `std::wstring` or `wchar_t` into a CHARSXP with `wcstombs`. Under the
  C locale a non-ASCII wide character fails to convert.
- Rcpp's own `test_wstring.R` (`inst/tinytest/cpp/wstring.cpp`) uses
  ASCII-only strings (`L"foo"`, `L"bar"`), so it passes either way and
  does not catch this.

PR 2 (`track/g4-r1-process-locale`) sets the process's locale from the
session's names. Until then a `Sys.setlocale` that the host honours but the
rule above does not cover keeps its "not implemented" error, and a GNU R
session's warning for a name the host lacks ("OS reports request to set
locale to ... cannot be honored") is already matched.

## Left open in this PR

- Pre-existing, now reachable in one more state: GNU R's relop sets
  `errno = 0` before `Scollate` and gives `NA` when it is set
  (`relop.c:595-599`). With no collator and `LC_CTYPE` "C", a UTF-8
  string that is not ASCII makes `translateChar` set it, so after
  `Sys.setlocale("LC_ALL", "C")` from a UTF-8 start GNU R gives
  `c("\u00e9", "e") < "a"` as `NA FALSE` and robigo `TRUE FALSE`
  (`sort`, `order` and `max` match).
- With no collator each builtin call opens and frees its `strcoll_l`
  locale (`newlocale`/`freelocale`) and each comparison makes two C
  strings: 2e5 scalar `<` take 0.17 s against 0.10 s with ICU (quick
  binary). Keeping the locale object in the isolate next to the decision
  removes that.
- `order()` with several keys and 32 or more rows ranks each string key up
  front (`sort.rs` `order_vector`'s fast path), so it can make the first
  `Scollate` call where GNU R's `listgreater` never reaches the string key
  (`order(40:1, rep(c("b", "a"), 20))` after a reset). Only the moment of
  the decision differs, and only when the environment changes between a
  reset and that call; the order is the same.
- The follow-up for the above (PR 2 or the foreman's choice): `locales`
  in the CI image, and the test builds its own `LOCPATH` with
  `localedef -i en_US -f UTF-8` so it cannot skip.
- SHLIB's `R_DEFAULT_PACKAGES=NULL` in `bin/R` is GNU R's but untested:
  the install test's package has no `src/`.

## Open item from #1242

When a thread's home isolate is dropped while a second isolate on that
thread lives, a signal that arrives between the second isolate's native
calls finds no home. That does not happen today: outside tests there is
one isolate per thread.
