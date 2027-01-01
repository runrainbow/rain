// The same work as bench.rn, through MySQL's own C client library.
#include <mysql.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

static void die(const char *what, const char *why) {
  fprintf(stderr, "%s: %s\n", what, why);
  exit(1);
}

static MYSQL *open_one(const char *socket) {
  MYSQL *c = mysql_init(NULL);
  unsigned long max = 134217728;
  unsigned int ssl = SSL_MODE_DISABLED;
  mysql_options(c, MYSQL_OPT_MAX_ALLOWED_PACKET, &max);
  mysql_options(c, MYSQL_OPT_SSL_MODE, &ssl);
  if (!mysql_real_connect(c, NULL, "bench", "bench", "bench", 0, socket, 0)) die("connect", mysql_error(c));
  return c;
}

static MYSQL_STMT *prepare(MYSQL *c, const char *sql) {
  MYSQL_STMT *s = mysql_stmt_init(c);
  if (mysql_stmt_prepare(s, sql, strlen(sql))) die("prepare", mysql_stmt_error(s));
  return s;
}

static char *copy(const char *from, unsigned long n) {
  char *to = malloc(n + 1);
  memcpy(to, from, n);
  to[n] = 0;
  return to;
}

// Keeps the compiler from dropping a copy nobody reads.
static long long keep(char *s, unsigned long n) {
  __asm__ volatile("" : : "r"(s) : "memory");
  free(s);
  return (long long)n;
}

#define SCAN "select id, name, score, made, note from people"

int main(int argc, char **argv) {
  const char *task = argv[1], *socket = argv[2];
  long n = atol(argv[3]);
  long long sum = 0;
  struct timespec a, b;
  mysql_library_init(0, NULL, NULL);
  clock_gettime(CLOCK_MONOTONIC, &a);
  if (!strcmp(task, "connect")) {
    for (long i = 0; i < n; i++) mysql_close(open_one(socket));
    sum = n;
  } else {
    MYSQL *c = open_one(socket);
    if (!strcmp(task, "ping")) {
      for (long i = 0; i < n; i++) if (mysql_ping(c)) die("ping", mysql_error(c));
      sum = n;
    } else if (!strcmp(task, "text")) {
      for (long i = 0; i < n; i++) {
        if (mysql_real_query(c, SCAN, strlen(SCAN))) die("query", mysql_error(c));
        MYSQL_RES *r = mysql_use_result(c);
        MYSQL_ROW row;
        while ((row = mysql_fetch_row(r))) {
          unsigned long *len = mysql_fetch_lengths(r);
          sum += strtoll(row[0], NULL, 10) + (long long)strtod(row[2], NULL);
          sum += keep(copy(row[1], len[1]), len[1]) + keep(copy(row[3], len[3]), len[3]);
          if (row[4]) sum += keep(copy(row[4], len[4]), len[4]);
        }
        if (mysql_errno(c)) die("fetch", mysql_error(c));
        mysql_free_result(r);
      }
    } else if (!strcmp(task, "point") || !strcmp(task, "binary")) {
      int point = task[0] == 'p';
      MYSQL_STMT *s = prepare(c, point ? "select id, name, score from people where id = ?" : SCAN);
      long long id, key;
      double score;
      char name[256], made[64], note[1024];
      unsigned long name_n, made_n, note_n;
      bool note_null;
      MYSQL_BIND in = {0}, out[5];
      memset(out, 0, sizeof out);
      in.buffer_type = MYSQL_TYPE_LONGLONG, in.buffer = &key;
      out[0].buffer_type = MYSQL_TYPE_LONGLONG, out[0].buffer = &id;
      out[1].buffer_type = MYSQL_TYPE_STRING, out[1].buffer = name, out[1].buffer_length = sizeof name, out[1].length = &name_n;
      out[2].buffer_type = MYSQL_TYPE_DOUBLE, out[2].buffer = &score;
      out[3].buffer_type = MYSQL_TYPE_STRING, out[3].buffer = made, out[3].buffer_length = sizeof made, out[3].length = &made_n;
      out[4].buffer_type = MYSQL_TYPE_STRING, out[4].buffer = note, out[4].buffer_length = sizeof note, out[4].length = &note_n;
      out[4].is_null = &note_null;
      if (point) mysql_stmt_bind_param(s, &in);
      mysql_stmt_bind_result(s, out);
      for (long i = 0; i < n; i++) {
        key = i * 7919 % 200000 + 1;
        if (mysql_stmt_execute(s)) die("execute", mysql_stmt_error(s));
        int e;
        while (!(e = mysql_stmt_fetch(s))) {
          sum += id + keep(copy(name, name_n), name_n);
          if (point) continue;
          sum += (long long)score + keep(copy(made, made_n), made_n);
          if (!note_null) sum += keep(copy(note, note_n), note_n);
        }
        if (e != MYSQL_NO_DATA) die("fetch", mysql_stmt_error(s));
      }
      mysql_stmt_close(s);
    } else if (!strcmp(task, "insert")) {
      MYSQL_STMT *s = prepare(c, "insert into scratch (name, score, note) values (?, ?, ?)");
      char name[64];
      unsigned long name_n;
      double score;
      MYSQL_BIND in[3];
      memset(in, 0, sizeof in);
      in[0].buffer_type = MYSQL_TYPE_STRING, in[0].buffer = name, in[0].buffer_length = sizeof name, in[0].length = &name_n;
      in[1].buffer_type = MYSQL_TYPE_DOUBLE, in[1].buffer = &score;
      in[2].buffer_type = MYSQL_TYPE_NULL;
      mysql_stmt_bind_param(s, in);
      if (mysql_query(c, "start transaction")) die("start", mysql_error(c));
      for (long i = 0; i < n; i++) {
        name_n = (unsigned long)snprintf(name, sizeof name, "person %ld", i);
        score = (double)i / 4.0;
        if (mysql_stmt_execute(s)) die("execute", mysql_stmt_error(s));
        sum += (long long)mysql_stmt_affected_rows(s);
      }
      if (mysql_query(c, "rollback")) die("rollback", mysql_error(c));
      mysql_stmt_close(s);
    } else if (!strcmp(task, "blob")) {
      unsigned long size = 33554432, got;
      char *blob = malloc(size), *back = malloc(size);
      memset(blob, 'x', size);
      MYSQL_STMT *s = prepare(c, "select ?");
      MYSQL_BIND in = {0}, out = {0};
      in.buffer_type = MYSQL_TYPE_BLOB, in.buffer = blob, in.buffer_length = size, in.length = &size;
      out.buffer_type = MYSQL_TYPE_BLOB, out.buffer = back, out.buffer_length = size, out.length = &got;
      mysql_stmt_bind_param(s, &in);
      for (long i = 0; i < n; i++) {
        if (mysql_stmt_execute(s)) die("execute", mysql_stmt_error(s));
        mysql_stmt_bind_result(s, &out);
        int e;
        while (!(e = mysql_stmt_fetch(s))) sum += (long long)got;
        if (e != MYSQL_NO_DATA) die("fetch", mysql_stmt_error(s));
      }
      mysql_stmt_close(s);
    } else die("task", task);
    mysql_close(c);
  }
  clock_gettime(CLOCK_MONOTONIC, &b);
  printf("%f %lld\n", (double)(b.tv_sec - a.tv_sec) + (double)(b.tv_nsec - a.tv_nsec) / 1e9, sum);
  return 0;
}
