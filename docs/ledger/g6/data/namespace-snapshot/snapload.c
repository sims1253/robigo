// Lower bound of a heap-image load (#1210): mmap an image file, intern its
// CHARSXPs into a pre-filled global string table, resolve its symbols in a
// pre-filled symbol table, then rewrite every pointer word through a
// relocation table (internal: base + offset; CHARSXP: the remap of the
// interned copy; symbol: the resolved address; external: a small table).
//
//   snapload gen FILE N_BYTES K_INTERNAL K_CHAR K_SYM K_EXT N_CHARS AVG_LEN N_SYMS
//   snapload load FILE [REPS] [fixed|read]  (read: pread into anonymous memory)
//   (default: mmap MAP_PRIVATE, relocated in place: copy-on-write faults)
//   old form: snapload load FILE [REPS] [fixed]   (fixed: no relocation, only the mmap and
//                                        page touches: an image mapped at its
//                                        link address)
//
// Image: header | chars (len u32 + bytes) | syms (len u32 + bytes) |
//        relocs (u32 word index, u32 kind<<28 | idx) | object area.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

typedef struct {
  uint64_t magic, n_bytes, n_relocs, n_chars, n_syms, chars_off, syms_off, relocs_off, objs_off;
} Hdr;

static uint64_t rng = 88172645463325252ull;
static uint64_t xr(void) { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; return rng; }

static uint64_t hash(const uint8_t *p, uint32_t n) {
  uint64_t h = 1469598103934665603ull;
  for (uint32_t i = 0; i < n; i++) h = (h ^ p[i]) * 1099511628211ull;
  return h;
}

// open-addressing table of (hash, ptr, len)
typedef struct { uint64_t h; const uint8_t *p; uint32_t n; void *obj; } Ent;
typedef struct { Ent *e; uint64_t mask, used; } Tab;
static void tab_init(Tab *t, uint64_t cap) { t->e = calloc(cap, sizeof(Ent)); t->mask = cap - 1; t->used = 0; }
static void *tab_intern(Tab *t, const uint8_t *p, uint32_t n, void *obj) {
  uint64_t h = hash(p, n), i = h & t->mask;
  for (;;) {
    Ent *e = &t->e[i];
    if (!e->p) { e->h = h; e->p = p; e->n = n; e->obj = obj; t->used++; return obj; }
    if (e->h == h && e->n == n && memcmp(e->p, p, n) == 0) return e->obj;
    i = (i + 1) & t->mask;
  }
}

static void fill_name(uint8_t *b, uint32_t n, uint64_t seed) {
  for (uint32_t i = 0; i < n; i++) b[i] = 'a' + (uint8_t)((seed >> (i % 50)) + i * 7) % 26;
}

static int gen(int argc, char **argv) {
  const char *f = argv[2];
  uint64_t nb = strtoull(argv[3], 0, 10), ki = strtoull(argv[4], 0, 10), kc = strtoull(argv[5], 0, 10),
           ks = strtoull(argv[6], 0, 10), ke = strtoull(argv[7], 0, 10), nc = strtoull(argv[8], 0, 10),
           al = strtoull(argv[9], 0, 10), ns = strtoull(argv[10], 0, 10);
  uint64_t nr = ki + kc + ks + ke;
  FILE *o = fopen(f, "wb");
  Hdr h = {0x534e4150, nb, nr, nc, ns, 0, 0, 0, 0};
  fwrite(&h, sizeof h, 1, o);
  h.chars_off = ftell(o);
  uint8_t buf[4096];
  for (uint64_t i = 0; i < nc; i++) {
    uint32_t n = (uint32_t)(1 + xr() % (2 * al));
    if (n > 4000) n = 4000;
    fill_name(buf, n, i * 2654435761u);
    buf[0] = 'A' + i % 26; memcpy(buf + 1, &i, n > 9 ? 8 : 0);
    fwrite(&n, 4, 1, o); fwrite(buf, 1, n, o);
  }
  h.syms_off = ftell(o);
  for (uint64_t i = 0; i < ns; i++) {
    uint32_t n = 4 + i % 12;
    fill_name(buf, n, i * 40503u + 7);
    memcpy(buf, &i, 4);
    fwrite(&n, 4, 1, o); fwrite(buf, 1, n, o);
  }
  // align
  while (ftell(o) % 8) fputc(0, o);
  h.relocs_off = ftell(o);
  uint64_t words = nb / 8;
  for (uint64_t i = 0; i < nr; i++) {
    uint32_t w = (uint32_t)((i * (words / (nr ? nr : 1))) % words); // ascending, spread
    uint32_t kind, idx;
    if (i % (nr / (kc + 1) + 1) == 0 && kc) { kind = 1; idx = xr() % (nc ? nc : 1); }
    else if (ks && xr() % nr < ks) { kind = 2; idx = xr() % (ns ? ns : 1); }
    else if (ke && xr() % nr < ke) { kind = 3; idx = xr() % 64; }
    else { kind = 0; idx = (uint32_t)(xr() % words) * 8; }
    uint32_t v = (kind << 28) | (idx & 0x0fffffff);
    fwrite(&w, 4, 1, o); fwrite(&v, 4, 1, o);
  }
  while (ftell(o) % 4096) fputc(0, o);
  h.objs_off = ftell(o);
  for (uint64_t i = 0; i < words; i++) { uint64_t x = xr(); fwrite(&x, 8, 1, o); }
  fseek(o, 0, SEEK_SET);
  fwrite(&h, sizeof h, 1, o);
  fclose(o);
  return 0;
}

static Tab chartab, symtab;
static uint8_t *ext[64];

static void *read_buf;
__attribute__((noinline)) uint64_t load_image(const char *f, int fixed) {
  int fd = open(f, O_RDONLY);
  struct stat st;
  fstat(fd, &st);
  uint8_t *m;
  if (fixed == 2) {
    // read into anonymous memory (a fresh mapping each time: its zero-fill
    // faults are counted, as a process's first load pays them)
    m = mmap(0, st.st_size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    size_t got = 0;
    while (got < (size_t)st.st_size) { ssize_t k = pread(fd, m + got, st.st_size - got, got); if (k <= 0) break; got += k; }
    read_buf = m;
  } else {
    m = mmap(0, st.st_size, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
  }
  close(fd);
  Hdr *h = (Hdr *)m;
  uint64_t *objs = (uint64_t *)(m + h->objs_off);
  if (fixed == 1) {
    // a mapping at its link address: only the pages touched (read here)
    uint64_t s = 0;
    for (uint64_t i = 0; i < h->n_bytes / 8; i += 512) s += objs[i];
    return s;
  }
  void **cmap = malloc(sizeof(void *) * (h->n_chars + 1));
  uint8_t *p = m + h->chars_off;
  for (uint64_t i = 0; i < h->n_chars; i++) {
    uint32_t n; memcpy(&n, p, 4);
    cmap[i] = tab_intern(&chartab, p + 4, n, p);
    p += 4 + n;
  }
  void **smap = malloc(sizeof(void *) * (h->n_syms + 1));
  p = m + h->syms_off;
  for (uint64_t i = 0; i < h->n_syms; i++) {
    uint32_t n; memcpy(&n, p, 4);
    smap[i] = tab_intern(&symtab, p + 4, n, p);
    p += 4 + n;
  }
  uint32_t *r = (uint32_t *)(m + h->relocs_off);
  uint64_t base = (uint64_t)objs;
  for (uint64_t i = 0; i < h->n_relocs; i++) {
    uint32_t w = r[2 * i], v = r[2 * i + 1], idx = v & 0x0fffffff;
    uint64_t val;
    switch (v >> 28) {
      case 0: val = base + idx; break;
      case 1: val = (uint64_t)cmap[idx]; break;
      case 2: val = (uint64_t)smap[idx]; break;
      default: val = (uint64_t)ext[idx & 63]; break;
    }
    objs[w] = val;
  }
  free(cmap); free(smap);
  return objs[0];
}

int main(int argc, char **argv) {
  if (argc > 2 && !strcmp(argv[1], "gen")) return gen(argc, argv);
  const char *f = argv[2];
  int reps = argc > 3 ? atoi(argv[3]) : 1;
  int fixed = argc > 4 && !strcmp(argv[4], "fixed") ? 1 : argc > 4 && !strcmp(argv[4], "read") ? 2 : 0;
  // the process's tables before the load: 32k strings, 16k symbols
  tab_init(&chartab, 1 << 17);
  tab_init(&symtab, 1 << 16);
  static uint8_t names[48000][16];
  for (int i = 0; i < 32000; i++) { fill_name(names[i], 12, i * 977u + 3); memcpy(names[i], &i, 4); tab_intern(&chartab, names[i], 12, names[i]); }
  for (int i = 32000; i < 48000; i++) { fill_name(names[i], 10, i * 131u + 5); memcpy(names[i], &i, 4); tab_intern(&symtab, names[i], 10, names[i]); }
  for (int i = 0; i < 64; i++) ext[i] = malloc(48);
  struct timespec a, b;
  double best = 1e30, sum = 0;
  uint64_t s = 0;
  for (int k = 0; k < reps; k++) {
    clock_gettime(CLOCK_MONOTONIC, &a);
    s += load_image(f, fixed);
    clock_gettime(CLOCK_MONOTONIC, &b);
    double us = (b.tv_sec - a.tv_sec) * 1e6 + (b.tv_nsec - a.tv_nsec) / 1e3;
    if (us < best) best = us;
    sum += us;
  }
  printf("load_us_min=%.1f load_us_mean=%.1f reps=%d sink=%llu\n", best, sum / reps, reps, (unsigned long long)(s & 1));
  return 0;
}
