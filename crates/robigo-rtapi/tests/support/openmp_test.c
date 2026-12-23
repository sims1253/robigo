/* OpenMP / foreign-thread C API safety probe (#1306): exercises C API
 * constants (`NA_STRING`, `R_BlankString`, `R_NilValue`, `R_ClassSymbol`,
 * `R_NamesSymbol`) and read-only non-allocating accessors (`STRING_PTR_RO`,
 * `CHAR`, `LENGTH`, `XLENGTH`, `DATAPTR_RO`, `INTEGER`, `INTEGER_RO`, `REAL`,
 * `REAL_RO`, `LOGICAL`, `LOGICAL_RO`, `IS_ASCII`, `IS_UTF8`, `getCharCE`,
 * `charIsASCII`, `R_isResizable`, `R_maxLength`, `Rf_isInteger`, `Rf_isNumeric`,
 * `Rf_isFactor`, `Rf_inherits`, `R_typeToChar`, `INTEGER_GET_REGION`,
 * `STRING_ELT`) from `#pragma omp parallel for` worker threads, plus
 * foreign-thread misuse entry points that must abort cleanly. */
#include <R.h>
#include <Rinternals.h>
#include <stdint.h>
#include <string.h>
#ifdef _OPENMP
#include <omp.h>
#endif

/* Internal read-only functions declared in Defn.h / Rinternals.h */
int IS_ASCII(SEXP x);
int IS_UTF8(SEXP x);
const char *R_typeToChar(SEXP x);

SEXP rt_omp_read_only(SEXP strs, SEXP ints, SEXP reals, SEXP lgls, SEXP fac,
                      SEXP unexp_seq, SEXP exp_seq, SEXP exp_defstr)
{
    /* Materialize exp_seq and exp_defstr on the main thread before entering
     * the OpenMP parallel region, as GNU R packages must do. */
    (void) INTEGER_RO(exp_seq);
    (void) STRING_PTR_RO(exp_defstr);

    R_xlen_t n_str = XLENGTH(strs);
    R_xlen_t n_int = XLENGTH(ints);
    R_xlen_t n_real = XLENGTH(reals);
    R_xlen_t n_lgl = XLENGTH(lgls);
    R_xlen_t n_seq = XLENGTH(unexp_seq);
    R_xlen_t n_def = XLENGTH(exp_defstr);

    int na_count = 0;
    int blank_count = 0;
    int ascii_count = 0;
    int utf8_count = 0;
    int ce_utf8_count = 0;
    int ce_native_count = 0;
    int byte_sum = 0;
    long long int_sum = 0;
    double real_sum = 0.0;
    int lgl_true = 0;
    long long unexp_seq_sum = 0;
    long long exp_seq_sum = 0;
    int exp_def_bytes = 0;
    int meta_ok = 1;
    int saw_worker = 0;
    int omp_enabled = 0;

#ifdef _OPENMP
    omp_enabled = 1;
    #pragma omp parallel num_threads(4) reduction(+:na_count,blank_count,ascii_count,utf8_count,ce_utf8_count,ce_native_count,byte_sum,int_sum,real_sum,lgl_true,unexp_seq_sum,exp_seq_sum,exp_def_bytes) reduction(&:meta_ok) reduction(|:saw_worker)
    {
        if (omp_get_thread_num() > 0)
            saw_worker = 1;

        /* Constants & predicates readable from worker threads */
        if (R_NilValue == NULL || NA_STRING == NULL || R_BlankString == NULL)
            meta_ok = 0;
        if (R_ClassSymbol == NULL || R_NamesSymbol == NULL)
            meta_ok = 0;
        if (LENGTH(R_NilValue) != 0)
            meta_ok = 0;
        if (TYPEOF(strs) != STRSXP || strcmp(R_typeToChar(strs), "character") != 0)
            meta_ok = 0;
        if (!Rf_isInteger(ints) || Rf_isInteger(fac) || !Rf_isFactor(fac))
            meta_ok = 0;
        if (!Rf_isNumeric(reals) || Rf_isNumeric(fac) || !Rf_inherits(fac, "factor"))
            meta_ok = 0;
        if (R_isResizable(ints) || R_maxLength(ints) != n_int)
            meta_ok = 0;
        if (XLENGTH(unexp_seq) != n_seq || LENGTH(exp_seq) != (int) n_seq)
            meta_ok = 0;
        if (XLENGTH(exp_defstr) != n_def || LENGTH(exp_defstr) != (int) n_def)
            meta_ok = 0;

        const SEXP *sp = STRING_PTR_RO(strs);
        const int *ip = INTEGER(ints);
        const int *ip_ro = INTEGER_RO(ints);
        const double *rp = REAL(reals);
        const double *rp_ro = REAL_RO(reals);
        const int *lp = LOGICAL(lgls);
        const int *lp_ro = LOGICAL_RO(lgls);
        const int *dp_int = (const int *) DATAPTR_RO(ints);
        const int *exp_ip = INTEGER_RO(exp_seq);
        const int *exp_ip2 = INTEGER(exp_seq);
        const SEXP *def_sp = STRING_PTR_RO(exp_defstr);

        if (ip != ip_ro || ip != dp_int || rp != rp_ro || lp != lp_ro || exp_ip != exp_ip2)
            meta_ok = 0;

        #pragma omp for schedule(static)
        for (R_xlen_t i = 0; i < n_str; i++) {
            SEXP s = sp[i];
            if (s == NA_STRING) {
                na_count += 1;
                if (charIsASCII(s))
                    meta_ok = 0;
            } else {
                if (s == R_BlankString)
                    blank_count += 1;
                if (IS_ASCII(s))
                    ascii_count += 1;
                if (IS_UTF8(s))
                    utf8_count += 1;
                cetype_t ce = getCharCE(s);
                if (ce == CE_UTF8)
                    ce_utf8_count += 1;
                else if (ce == CE_NATIVE)
                    ce_native_count += 1;
                if (IS_ASCII(s) != charIsASCII(s))
                    meta_ok = 0;
                const char *c = CHAR(s);
                int len = LENGTH(s);
                if ((int) strlen(c) != len)
                    meta_ok = 0;
                byte_sum += len;
            }
        }

        #pragma omp for schedule(static)
        for (R_xlen_t i = 0; i < n_int; i++)
            int_sum += ip[i];

        #pragma omp for schedule(static)
        for (R_xlen_t i = 0; i < n_real; i++)
            real_sum += rp[i];

        #pragma omp for schedule(static)
        for (R_xlen_t i = 0; i < n_lgl; i++)
            lgl_true += (lp[i] == 1);

        /* Unexpanded compact intseq: INTEGER_GET_REGION & INTEGER_ELT off main thread */
        #pragma omp for schedule(static)
        for (R_xlen_t i = 0; i < n_seq; i += 8) {
            int buf[8];
            R_xlen_t got = INTEGER_GET_REGION(unexp_seq, i, 8, buf);
            for (R_xlen_t k = 0; k < got; k++)
                unexp_seq_sum += buf[k];
        }

        /* Materialized compact intseq: INTEGER_RO / INTEGER off main thread */
        #pragma omp for schedule(static)
        for (R_xlen_t i = 0; i < n_seq; i++)
            exp_seq_sum += exp_ip[i];

        /* Materialized deferred_string ALTREP: STRING_PTR_RO / STRING_ELT off main thread */
        #pragma omp for schedule(static)
        for (R_xlen_t i = 0; i < n_def; i++) {
            SEXP s1 = def_sp[i];
            SEXP s2 = STRING_ELT(exp_defstr, i);
            if (s1 != s2 || s1 == NA_STRING)
                meta_ok = 0;
            exp_def_bytes += LENGTH(s1);
        }
    }
#else
    /* Serial fallback when built without OpenMP. */
    const SEXP *sp = STRING_PTR_RO(strs);
    const int *ip = INTEGER_RO(ints);
    const double *rp = REAL_RO(reals);
    const int *lp = LOGICAL_RO(lgls);
    const int *exp_ip = INTEGER_RO(exp_seq);
    const SEXP *def_sp = STRING_PTR_RO(exp_defstr);
    for (R_xlen_t i = 0; i < n_str; i++) {
        SEXP s = sp[i];
        if (s == NA_STRING) {
            na_count += 1;
        } else {
            if (s == R_BlankString) blank_count += 1;
            if (IS_ASCII(s)) ascii_count += 1;
            if (IS_UTF8(s)) utf8_count += 1;
            cetype_t ce = getCharCE(s);
            if (ce == CE_UTF8) ce_utf8_count += 1;
            else if (ce == CE_NATIVE) ce_native_count += 1;
            byte_sum += LENGTH(s);
        }
    }
    for (R_xlen_t i = 0; i < n_int; i++) int_sum += ip[i];
    for (R_xlen_t i = 0; i < n_real; i++) real_sum += rp[i];
    for (R_xlen_t i = 0; i < n_lgl; i++) lgl_true += (lp[i] == 1);
    for (R_xlen_t i = 0; i < n_seq; i += 8) {
        int buf[8];
        R_xlen_t got = INTEGER_GET_REGION(unexp_seq, i, 8, buf);
        for (R_xlen_t k = 0; k < got; k++) unexp_seq_sum += buf[k];
    }
    for (R_xlen_t i = 0; i < n_seq; i++) exp_seq_sum += exp_ip[i];
    for (R_xlen_t i = 0; i < n_def; i++) exp_def_bytes += LENGTH(def_sp[i]);
#endif

    SEXP ans = PROTECT(Rf_allocVector(INTSXP, 16));
    int *out = INTEGER(ans);
    out[0] = omp_enabled;
    out[1] = saw_worker;
    out[2] = meta_ok;
    out[3] = na_count;
    out[4] = blank_count;
    out[5] = ascii_count;
    out[6] = utf8_count;
    out[7] = ce_utf8_count;
    out[8] = ce_native_count;
    out[9] = byte_sum;
    out[10] = (int) int_sum;
    out[11] = (int) real_sum;
    out[12] = lgl_true;
    out[13] = (int) unexp_seq_sum;
    out[14] = (int) exp_seq_sum;
    out[15] = exp_def_bytes;
    UNPROTECT(1);
    return ans;
}

/* Misuse probe: calling isolate-requiring C API entry points from a foreign
 * OpenMP worker thread must abort cleanly with "no isolate runs C code". */
SEXP rt_omp_misuse(SEXP mode_s, SEXP unexp_seq)
{
    int mode = INTEGER(mode_s)[0];
#ifdef _OPENMP
    #pragma omp parallel num_threads(2)
    {
        if (omp_get_thread_num() == 1) {
            if (mode == 0) {
                PROTECT(R_NilValue);
            } else if (mode == 1) {
                (void) Rf_ScalarLogical(1);
            } else if (mode == 2) {
                (void) Rf_allocVector(INTSXP, 1);
            } else {
                /* Unmaterialized ALTREP materialization off the main thread */
                (void) DATAPTR_RO(unexp_seq);
            }
        }
    }
#else
    (void) mode;
    (void) unexp_seq;
#endif
    return R_NilValue;
}
