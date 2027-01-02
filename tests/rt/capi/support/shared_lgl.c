// Which logical object a value is, seen from C: GNU R's shared
// R_TrueValue, R_FalseValue or R_LogicalNAValue, which ScalarLogical
// returns (Rinlinedfuns.h) and which data.table's setattr compares with,
// or one of its own (allocVector, mkTrue)
// (tests/rt/capi/shared-logicals.R).
#include <R.h>
#include <Rinternals.h>

SEXP rt_lgl_which(SEXP x)
{
    if (x == ScalarLogical(TRUE)) return mkString("R_TrueValue");
    if (x == ScalarLogical(FALSE)) return mkString("R_FalseValue");
    if (x == ScalarLogical(NA_LOGICAL)) return mkString("R_LogicalNAValue");
    return mkString(TYPEOF(x) == LGLSXP ? "own" : "not a logical");
}
