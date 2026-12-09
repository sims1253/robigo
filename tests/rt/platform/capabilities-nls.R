# capabilities("NLS"): GNU R 4.6.2 is built with natural language support.
# robigo-rt translates no messages (robigo-rtbuiltins errors.rs, gettext is
# the identity), so it reports FALSE; withr's with_language() checks it
# (has_nls()) before it warns. Unratcheted: a gap, not a bug to hide.
capabilities("NLS")
