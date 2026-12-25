/* What ICU 76.1's collators say, for robigo-text's tests/collate-locales.rs.
 *
 *   icu-collate locales < NAMES     name, actual and valid locale of each
 *   icu-collate order N < NAMES     N random strings of each name, sorted
 *   icu-collate available           the names of ICU's own locales
 *
 * A collator is opened as GNU R's Scollate opens it (util.c):
 * uloc_setDefault(name), ucol_open(NULL). The strings mix the characters of
 * the collation's own rules (single, and in runs, which are its
 * contractions) with a few Latin letters, digits and marks, and are in FCD
 * form unless the collation normalizes. A line `= string` equals the string
 * before it; `< string` follows it. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unicode/ucol.h>
#include <unicode/uloc.h>
#include <unicode/unorm.h>
#include <unicode/ustring.h>
#include <unicode/uversion.h>

static uint64_t seed;
static unsigned below(unsigned n) {
  uint64_t z = (seed += 0x9e3779b97f4a7c15u);
  z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9u;
  z = (z ^ (z >> 27)) * 0x94d049bb133111ebu;
  return (unsigned)((z ^ (z >> 31)) % n);
}

static UCollator *coll;
static int cmp(const void *a, const void *b) {
  UErrorCode e = 0;
  return ucol_strcollUTF8(coll, *(char *const *)a, -1, *(char *const *)b, -1, &e);
}

/* The characters of the rules, without their syntax and [options]. */
static int alphabet(UChar32 *out, int max) {
  int32_t len;
  const UChar *r = ucol_getRules(coll, &len);
  int n = 0, depth = 0;
  for (int i = 0; i < len && n < max;) {
    UChar32 c;
    U16_NEXT(r, i, len, c);
    if (c == '[') depth++;
    else if (c == ']') depth--;
    else if (!depth && (c >= 0x80 || (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z'))
             && !U_IS_SURROGATE(c) && !U_IS_UNICODE_NONCHAR(c) && c != 0x2028 && c != 0x2029 && c != 0x85)
      out[n++] = c;
  }
  return n;
}

static char *string(const UChar32 *al, int n, int normalizes) {
  static const UChar32 common[] = {'a', 'A', 'b', 'c', 'C', 'e', 'i', 'I', 'l', 'n', 'o', 'z', 'Z', '1', '2', ' ', '-', '.',
                                   0xe9, 0xf6, 0xdf, 0x301, 0x308, 0x30c, 0x327, 0x3b1, 0x436, 0x5d0, 0x628, 0x915, 0x4e00, 0xac00};
  for (;;) {
    UChar u[64];
    int k = 0;
    for (int j = 1 + below(5); j > 0; j--) {
      if (n == 0 || below(5) < 2) {
        U16_APPEND_UNSAFE(u, k, common[below(sizeof common / sizeof *common)]);
      } else {
        int at = below(n), run = below(2) ? 1 : 1 + below(3);
        for (int i = at; i < n && i < at + run; i++) U16_APPEND_UNSAFE(u, k, al[i]);
      }
    }
    UErrorCode e = 0;
    if (!normalizes && unorm_quickCheck(u, k, UNORM_FCD, &e) != UNORM_YES) continue;
    /* (the Tibetan composite vowels: never FCD to the collation) */
    int bad = 0;
    for (int i = 0; i < k; i++) bad |= u[i] == 0xf73 || u[i] == 0xf75 || u[i] == 0xf81;
    if (!normalizes && bad) continue;
    char b[256];
    int32_t l;
    u_strToUTF8(b, sizeof b, &l, u, k, &e);
    if (U_FAILURE(e)) abort();
    return strdup(b);
  }
}

int main(int argc, char **argv) {
  if (strcmp(U_ICU_VERSION, "76.1")) return fprintf(stderr, "ICU %s is not 76.1\n", U_ICU_VERSION), 1;
  int order = argc > 2 && !strcmp(argv[1], "order"), count = order ? atoi(argv[2]) : 0;
  if (order && count <= 0) return fprintf(stderr, "N must be positive\n"), 1;
  if (argc > 1 && !strcmp(argv[1], "available")) {
    for (int i = 0; i < uloc_countAvailable(); i++) puts(uloc_getAvailable(i));
    return 0;
  }
  char name[256];
  while (fgets(name, sizeof name, stdin)) {
    name[strcspn(name, "\n")] = 0;
    UErrorCode e = 0;
    uloc_setDefault(name, &e);
    coll = ucol_open(NULL, &e);
    if (U_FAILURE(e)) return fprintf(stderr, "%s: %s\n", name, u_errorName(e)), 1;
    if (!order) {
      const char *actual = ucol_getLocaleByType(coll, ULOC_ACTUAL_LOCALE, &e);
      printf("%s\t%s\t%s\n", name, actual, ucol_getLocaleByType(coll, ULOC_VALID_LOCALE, &e));
    } else {
      static UChar32 al[1 << 16];
      int n = alphabet(al, 1 << 16);
      int normalizes = ucol_getAttribute(coll, UCOL_NORMALIZATION_MODE, &e) == UCOL_ON;
      seed = 76;
      char **x = malloc(count * sizeof *x);
      if (!x) abort();
      for (int i = 0; i < count; i++) x[i] = string(al, n, normalizes);
      qsort(x, count, sizeof *x, cmp);
      printf("# %s\n", name);
      for (int i = 0; i < count; i++)
        if (i == 0 || strcmp(x[i], x[i - 1])) printf("%c %s\n", i && cmp(&x[i - 1], &x[i]) == 0 ? '=' : '<', x[i]);
      for (int i = 0; i < count; i++) free(x[i]);
      free(x);
    }
    ucol_close(coll);
  }
  return 0;
}
