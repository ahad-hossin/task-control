/* What SQLite needs of a C library and of an operating system. The history lies in memory only. */
#include "sqlite3.h"
#include <math.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

__attribute__((import_module("web"), import_name("unix"))) double web_unix(void);

size_t strlen(const char *s) { const char *e = s; while (*e) e++; return e - s; }
int strcmp(const char *a, const char *b) {
  while (*a && *a == *b) a++, b++;
  return (unsigned char)*a - (unsigned char)*b;
}
int strncmp(const char *a, const char *b, size_t n) {
  while (n && *a && *a == *b) a++, b++, n--;
  return n ? (unsigned char)*a - (unsigned char)*b : 0;
}
char *strchr(const char *s, int c) {
  for (;; s++) { if (*s == (char)c) return (char *)s; if (!*s) return 0; }
}
char *strrchr(const char *s, int c) {
  const char *at = 0;
  for (;; s++) { if (*s == (char)c) at = s; if (!*s) return (char *)at; }
}
size_t strcspn(const char *s, const char *of) {
  size_t n = 0;
  while (s[n] && !strchr(of, s[n])) n++;
  return n;
}
size_t strspn(const char *s, const char *of) {
  size_t n = 0;
  while (s[n] && strchr(of, s[n])) n++;
  return n;
}
void *memchr(const void *s, int c, size_t n) {
  const unsigned char *p = s;
  for (; n; n--, p++) if (*p == (unsigned char)c) return (void *)p;
  return 0;
}
int atoi(const char *s) {
  int n = 0, neg = *s == '-';
  for (s += neg; *s >= '0' && *s <= '9'; s++) n = n * 10 + (*s - '0');
  return neg ? -n : n;
}
time_t time(time_t *t) { time_t now = (time_t)(web_unix() / 1000.0); if (t) *t = now; return now; }
struct tm *localtime_r(const time_t *t, struct tm *out) { (void)t; memset(out, 0, sizeof *out); return 0; }

/* A VFS that has no files. */
static int open(sqlite3_vfs *v, const char *n, sqlite3_file *f, int a, int *b) { f->pMethods = 0; return SQLITE_CANTOPEN; }
static int del(sqlite3_vfs *v, const char *n, int s) { return SQLITE_OK; }
static int access_(sqlite3_vfs *v, const char *n, int f, int *out) { *out = 0; return SQLITE_OK; }
static int full(sqlite3_vfs *v, const char *n, int len, char *out) { sqlite3_snprintf(len, out, "%s", n); return SQLITE_OK; }
static int noise(sqlite3_vfs *v, int n, char *out) { for (int i = 0; i < n; i++) out[i] = (char)(i * 37 + 11); return n; }
static int nap(sqlite3_vfs *v, int us) { return us; }
static int day(sqlite3_vfs *v, double *out) { *out = web_unix() / 86400000.0 + 2440587.5; return SQLITE_OK; }
static int last(sqlite3_vfs *v, int n, char *out) { return 0; }
static sqlite3_vfs none = {1, sizeof(sqlite3_file), 256, 0, "none", 0, open, del, access_, full, 0, 0, 0, 0, noise, nap, day, last};
int sqlite3_os_init(void) { return sqlite3_vfs_register(&none, 1); }
int sqlite3_os_end(void) { return SQLITE_OK; }
