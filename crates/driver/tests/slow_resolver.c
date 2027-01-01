// A slow resolver: names with ".slow.test" in them wait SLOW_MS
// milliseconds (3000 unless set) in getaddrinfo, then answer as
// 127.0.0.1 does. It counts the lookups waiting at once and the threads
// that ever waited, and logs each new highest on stderr.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <netdb.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static int now, most, nthreads;
static pthread_t threads[8192];

static int slow(const char *node) { return node && strstr(node, ".slow.test") != 0; }

static void wait_a_while(void) {
  const char *s = getenv("SLOW_MS");
  long ms = s ? atol(s) : 3000;
  struct timespec t = {ms / 1000, (ms % 1000) * 1000000L};
  while (nanosleep(&t, &t) != 0 && errno == EINTR) {
  }
}

static void begin(void) {
  pthread_mutex_lock(&lock);
  if (++now > most) {
    most = now;
    fprintf(stderr, "shim: at once %d\n", most);
  }
  pthread_t me = pthread_self();
  int seen = 0;
  for (int i = 0; i < nthreads; i++)
    if (pthread_equal(threads[i], me)) seen = 1;
  if (!seen && nthreads < 8192) {
    threads[nthreads++] = me;
    fprintf(stderr, "shim: threads %d\n", nthreads);
  }
  pthread_mutex_unlock(&lock);
}

static void end(void) {
  pthread_mutex_lock(&lock);
  now--;
  pthread_mutex_unlock(&lock);
}

typedef int (*gai_fn)(const char *, const char *, const struct addrinfo *, struct addrinfo **);

static int answer(gai_fn real, const char *node, const char *service, const struct addrinfo *hints,
                  struct addrinfo **res) {
  if (!slow(node)) return real(node, service, hints, res);
  begin();
  wait_a_while();
  end();
  return real("127.0.0.1", service, hints, res);
}

#ifdef __APPLE__
static int shim_getaddrinfo(const char *node, const char *service, const struct addrinfo *hints,
                            struct addrinfo **res) {
  return answer(getaddrinfo, node, service, hints, res);
}
__attribute__((used)) static struct {
  const void *with, *what;
} interposed[] __attribute__((section("__DATA,__interpose"))) = {
    {(const void *)shim_getaddrinfo, (const void *)getaddrinfo},
};
#else
int getaddrinfo(const char *node, const char *service, const struct addrinfo *hints, struct addrinfo **res) {
  gai_fn real = (gai_fn)dlsym(RTLD_NEXT, "getaddrinfo");
  return answer(real, node, service, hints, res);
}
#endif
