/* robigo's Print.h for GNU R's base-package natives (docs/g3.md §10):
 * GNU R 4.6.2's src/include/Print.h is the spec. R_print is per-isolate
 * (L6), accessed via robigo_rtapi_r_print(). */
#ifndef PRINT_H_
#define PRINT_H_

#include <Defn.h>
#include <PrtUtil.h>
#include <R_ext/Print.h>

#define EncodeElement0 Rf_EncodeElement0
#define R_print_par_t R_PrintData

R_PrintData *robigo_rtapi_r_print(void);
#define R_print (*robigo_rtapi_r_print())

/* Returns a pointer into the isolate's reusable encoding buffer, valid only
 * until the next EncodeElement0 call on the same isolate. */
const char *EncodeElement0(SEXP, R_xlen_t, int, const char *);

#endif /* PRINT_H_ */
