/* robigo's Defn.h for GNU R's base-package natives (docs/g3.md §10, the A5
 * note's decision H): GNU R 4.6.2's src/include/Defn.h is the spec, and each
 * declaration here has GNU R's name, type and size (its line in a comment).
 * What the natives robigo builds use is here; robigo-rtcore's Defn.h,
 * included next, holds the contexts and the sxpinfo masks, which the
 * runtime shares. There is no USE_RINTERNALS: the accessors are the API's
 * functions, and GNU R's per-session globals are per isolate, macros over
 * robigo_cg (robigo_capi.h), as robigo's Rinternals.h makes them. */
#ifndef ROBIGO_NATIVES_DEFN_H_
#define ROBIGO_NATIVES_DEFN_H_
/* Prevent GNU R's internal headers (e.g. Print.h -> "Defn.h") from pulling
 * in GNU R's own src/include/Defn.h on top of this header. */
#ifndef DEFN_H_
#define DEFN_H_
#endif
#ifndef USE_BASE_R_SUPPORT
#define USE_BASE_R_SUPPORT
#endif

#include <limits.h>
#include <math.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <wchar.h>
#include <R.h>
#include <Rinternals.h>
#include <R_ext/Visibility.h>
#include_next <Defn.h>

#define MAXELTSIZE 8192                        /* 85 */
#define FILESEP "/"                            /* 993 (Unix) */
#ifdef PATH_MAX
#define R_PATH_MAX PATH_MAX                    /* 1150 */
#else
#define R_PATH_MAX 5000                        /* 1153 */
#endif
#define streql(s, t) (!strcmp((s), (t)))       /* 1498 */
#define R_EOF -1                               /* 1531 */
#define Rexp10(x) pow(10.0, (x))               /* 2589 */

/* the symbols (1553-1554) */
#define R_SrcfileSymbol (robigo_cg->R_SrcfileSymbol)
#define R_SrcrefSymbol (robigo_cg->R_SrcrefSymbol)

/* the parser's globals (1646-1655) */
#define PARSE_ERROR_SIZE 256
#define PARSE_CONTEXT_SIZE 256
/* (before the names become macros) */
_Static_assert(sizeof(((struct robigo_cglobals *) 0)->R_ParseErrorMsg) == PARSE_ERROR_SIZE, "R_ParseErrorMsg");
_Static_assert(sizeof(((struct robigo_cglobals *) 0)->R_ParseContext) == PARSE_CONTEXT_SIZE, "R_ParseContext");
#define R_ParseError (robigo_cg->R_ParseError)
#define R_ParseErrorMsg (robigo_cg->R_ParseErrorMsg)
#define R_ParseContext (robigo_cg->R_ParseContext)
#define R_ParseContextLast (robigo_cg->R_ParseContextLast)
#define R_ParseContextLine (robigo_cg->R_ParseContextLine)

/* the locale's (1680, 1682) */
#define mbcslocale (robigo_cg->mbcslocale)
#define R_MB_CUR_MAX (robigo_cg->R_MB_CUR_MAX)

/* contexts (1864, 1895, 2310, 2312) */
#define begincontext Rf_begincontext
#define endcontext Rf_endcontext
void begincontext(RCNTXT*, int, SEXP, SEXP, SEXP, SEXP, SEXP);
void endcontext(RCNTXT*);

/* files (2044, 2496) and the dirent wrappers (2116-2124) */
bool R_FileExists(const char *);
FILE *RC_fopen(const SEXP fn, const char *mode, const Rboolean expand);
struct R_dirent {
    char *d_name; /* null-terminated filename */
};
typedef struct R_DIR_INTERNAL R_DIR;
R_DIR *R_opendir(const char *name);
struct R_dirent *R_readdir(R_DIR *rdir);
int R_closedir(R_DIR *rdir);

/* environments (2062, 2270) */
SEXP Rf_findVar(SEXP, SEXP);
SEXP R_NewHashedEnv(SEXP, int);

/* multibyte strings (1949, 2425-2456, 2512) */
#define Mbrtowc Rf_mbrtowc
#define mbs_init(x) memset(x, 0, sizeof(mbstate_t))
#define mbcsToUcs2 Rf_mbcsToUcs2
#define mbcsValid Rf_mbcsValid
#define strIsASCII Rf_strIsASCII
#define translateCharFP Rf_translateCharFP
#define ucstoutf8 Rf_ucstoutf8
#define utf8clen Rf_utf8clen
#define utf8toucs Rf_utf8toucs
#define utf8towcs Rf_utf8towcs
typedef unsigned short R_ucs2_t;
SEXP Rf_installTrChar(SEXP);
#define wtransChar Rf_wtransChar
const wchar_t *Rf_wtransChar(SEXP);
size_t Mbrtowc(wchar_t *wc, const char *s, size_t n, mbstate_t *ps);
char *Rf_strchr(char *s, int c);
const char *Rf_strchr_const(const char *s, int c);
Rboolean Rf_strIsASCII(const char *str);
int Rf_utf8clen(char c);
size_t Rf_mbcsToUcs2(const char *in, R_ucs2_t *out, int nout, int enc);
size_t Rf_utf8toucs(wchar_t *wc, const char *s);
size_t Rf_utf8towcs(wchar_t *wc, const char *s, size_t n);
size_t Rf_ucstoutf8(char *s, const unsigned int wc);
Rboolean Rf_mbcsValid(const char *str);
Rboolean Rf_utf8Valid(const char *str);
#define utf8Valid Rf_utf8Valid
const char *Rf_translateCharFP(SEXP);
extern const char *locale2charset(const char *);

/* process / pipes (1843, 1846) */
FILE *R_popen(const char *, const char *);
int R_system(const char *);

/* per-isolate globals reached via leaf getters (L6) */
char *robigo_rtapi_R_Home(void);
const char *robigo_rtapi_R_TempDir(void);
Rboolean *robigo_rtapi_R_Visible(void);
Rboolean robigo_rtapi_utf8locale(void);
Rboolean robigo_rtapi_known_to_be_latin1(void);
const char *robigo_rtapi_OutDec(void);
Rboolean *robigo_rtapi_R_interrupts_suspended(void);
int *robigo_rtapi_R_interrupts_pending(void);
unsigned int robigo_rtapi_max_contour_segments(void);

#define R_Home (robigo_rtapi_R_Home())
#define R_TempDir (robigo_rtapi_R_TempDir())
#define R_Visible (*robigo_rtapi_R_Visible())
#define utf8locale (robigo_rtapi_utf8locale())
#define known_to_be_latin1 (robigo_rtapi_known_to_be_latin1())
#define OutDec (robigo_rtapi_OutDec())
#define R_interrupts_suspended (*robigo_rtapi_R_interrupts_suspended())
#define R_interrupts_pending (*robigo_rtapi_R_interrupts_pending())
#define max_contour_segments (robigo_rtapi_max_contour_segments())

/* interrupt suspension (2537, also suppresses GraphicsDevice.h's fallback) */
extern void Rf_onintr(void);
#define BEGIN_SUSPEND_INTERRUPTS do { \
    Rboolean __oldsusp__ = R_interrupts_suspended; \
    R_interrupts_suspended = TRUE;
#define END_SUSPEND_INTERRUPTS R_interrupts_suspended = __oldsusp__; \
    if (R_interrupts_pending && !R_interrupts_suspended) \
        Rf_onintr(); \
} while(0)

/* ../../main/print.c (2096-2112) */
typedef struct {
    int width;
    int na_width;
    int na_width_noquote;
    int digits;
    int scipen;
    int gap;
    int quote;
    int right;
    int max;
    SEXP na_string;
    SEXP na_string_noquote;
    int useSource;
    int cutoff;
    SEXP env;
    SEXP callArgs;
} R_PrintData;

/* stats / methods internals */
int robigo_rtapi_num_math_threads(void);
#define R_num_math_threads (robigo_rtapi_num_math_threads())
SEXP robigo_rtapi_methods_namespace(void);
#define R_MethodsNamespace (robigo_rtapi_methods_namespace())
NORET void UNIMPLEMENTED_TYPE(const char *s, SEXP x);
SEXP do_set_prim_method(SEXP op, const char *code_string, SEXP fundef, SEXP mlist);
SEXP R_execMethod(SEXP op, SEXP rho);
SEXP R_subassign3_dflt(SEXP call, SEXP x, SEXP nlist, SEXP val);
const char *getPRIMNAME(SEXP object);
void Rf_copyMostAttribNoTs(SEXP inp, SEXP ans);
#define copyMostAttribNoTs Rf_copyMostAttribNoTs
SEXP Rf_deparse1(SEXP call, bool abbrev, int opts);
#define deparse1 Rf_deparse1
#define SIMPLEDEPARSE 0
SEXP Rf_deparse1line(SEXP call, bool abbrev);
#define deparse1line Rf_deparse1line
const char *Rf_EncodeChar(SEXP x);
#define EncodeChar Rf_EncodeChar
SEXP Rf_NewEnvironment(SEXP namelist, SEXP valuelist, SEXP rho);
#define NewEnvironment Rf_NewEnvironment
SEXP Rf_allocLang(int n);
SEXP Rf_mkFalse(void);
#define mkFalse Rf_mkFalse
int IS_LONG_VEC(SEXP x);
SEXP SETCADDDR(SEXP x, SEXP y);
void SET_ATTRIB(SEXP x, SEXP v);
void SET_OBJECT(SEXP x, int v);
SEXP R_ParentEnv(SEXP env);
#define CLOENV(x) R_ClosureEnv(x)
#define ENSURE_NAMEDMAX(v) MARK_NOT_MUTABLE(v)
#define LDOUBLE long double
int IS_CACHED(SEXP x);
int ENC_KNOWN(SEXP x);
int DDVAL(SEXP x);
SEXP SYMVALUE(SEXP x);
SEXP INTERNAL(SEXP x);
SEXP Rf_findVarInFrame(SEXP, SEXP);
SEXP Rf_substitute(SEXP, SEXP);
const char *R_typeToChar(SEXP);
SEXP R_data_class(SEXP, Rboolean);
typedef SEXP (*R_stdGen_ptr_t)(SEXP, SEXP, SEXP);
R_stdGen_ptr_t R_set_standardGeneric_ptr(R_stdGen_ptr_t, SEXP);
void R_set_quick_method_check(R_stdGen_ptr_t);
SEXP R_deferred_default_method(void);
SEXP R_set_prim_method(SEXP fname, SEXP op, SEXP code_vec, SEXP fundef, SEXP mlist);
SEXP R_primitive_methods(SEXP op);
SEXP R_primitive_generic(SEXP op);
typedef struct { SEXP cell; } R_varloc_t;
#define R_VARLOC_IS_NULL(loc) ((loc).cell == NULL)
R_varloc_t R_findVarLocInFrame(SEXP rho, SEXP symbol);
Rboolean R_GetVarLocMISSING(R_varloc_t vl);

/* console (2031-2035) */
#define CONSOLE_BUFFER_SIZE 4096
int R_ReadConsole(const char *, unsigned char *, int, int);
void R_ClearerrConsole(void);

/* io.c / typeconvert / writetable (Defn.h 1919, 1986, 2003, 2112, 2324, 2403) */
double R_strtod5(const char *str, char **endptr, char dec, Rboolean NA, int exact);
void SET_TYPEOF(SEXP x, int v);
#define sortVector Rf_sortVector
void sortVector(SEXP, Rboolean);
SEXP Rf_matchE(SEXP, SEXP, int, SEXP);
#define PrintDefaults Rf_PrintDefaults
void PrintDefaults(void);

/* object.size (205-227, 1043, 1291-1304, 2423): GNU R 4.6.2 LP64 sizes */
typedef size_t R_size_t;
typedef struct SEXPREC { void *_words[7]; } SEXPREC;
typedef struct { void *_words[6]; } SEXPREC_ALIGN;
typedef union { SEXP backpointer; double align; } VECREC;
#define BYTE2VEC(n) (((n)>0)?(((n)-1)/sizeof(VECREC)+1):0)
#define INT2VEC(n) (((n)>0)?(((n)*sizeof(int)-1)/sizeof(VECREC)+1):0)
#define FLOAT2VEC(n) (((n)>0)?(((n)*sizeof(double)-1)/sizeof(VECREC)+1):0)
#define COMPLEX2VEC(n) (((n)>0)?(((n)*sizeof(Rcomplex)-1)/sizeof(VECREC)+1):0)
#define PTR2VEC(n) (((n)>0)?(((n)*sizeof(SEXP)-1)/sizeof(VECREC)+1):0)
SEXP ATTRIB(SEXP);
#define FORMALS(x) R_ClosureFormals(x)
#define BODY(x) R_ClosureBody(x)
#define EXTPTR_PROT(x) R_ExternalPtrProtected(x)
#define EXTPTR_TAG(x) R_ExternalPtrTag(x)

#endif /* ROBIGO_NATIVES_DEFN_H_ */
