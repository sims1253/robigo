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

#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <wchar.h>
#include <R.h>
#include <Rinternals.h>
#include_next <Defn.h>

#define MAXELTSIZE 8192                        /* 85 */
#define FILESEP "/"                            /* 993 (Unix) */
#define streql(s, t) (!strcmp((s), (t)))       /* 1498 */
#define R_EOF -1                               /* 1531 */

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
/* robigo-rt isolates run under C.UTF-8 or C (never latin1); revisit if a
 * latin1 locale is ever added. */
#define known_to_be_latin1 0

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

/* multibyte strings (1949, 2444-2456) */
#define Mbrtowc Rf_mbrtowc
#define mbs_init(x) memset(x, 0, sizeof(mbstate_t))
SEXP Rf_installTrChar(SEXP);
#define wtransChar Rf_wtransChar
const wchar_t *Rf_wtransChar(SEXP);
size_t Mbrtowc(wchar_t *wc, const char *s, size_t n, mbstate_t *ps);
char *Rf_strchr(char *s, int c);
const char *Rf_strchr_const(const char *s, int c);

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
SEXP Rf_deparse1(SEXP call, bool abbrev, int opts);
SEXP Rf_deparse1line(SEXP call, bool abbrev);
const char *Rf_EncodeChar(SEXP x);
SEXP Rf_NewEnvironment(SEXP namelist, SEXP valuelist, SEXP rho);
SEXP Rf_allocLang(int n);
SEXP Rf_mkFalse(void);
int IS_LONG_VEC(SEXP x);
SEXP SETCADDDR(SEXP x, SEXP y);
void SET_ATTRIB(SEXP x, SEXP v);
SEXP R_ParentEnv(SEXP env);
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
