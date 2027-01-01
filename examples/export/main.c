// Calls the Rain library from C. Build and run:
//   rain build --lib
//   cc main.c -Ilib -Llib -lrainmath -Wl,-rpath,lib -o main && ./main
#include <stdio.h>
#include "rainmath.h"

int main(void) {
  printf("add(2, 3) = %lld\n", (long long)rainmath_add(2, 3));
  printf("fib(50) = %lld\n", (long long)rainmath_fib(50));
  printf("is_prime(97) = %s\n", rainmath_is_prime(97) ? "true" : "false");
  double xs[] = {1.5, 2.5, 6.0};
  printf("mean = %.2f\n", rainmath_mean(xs, 3));
  char *s = rainmath_greet("C");
  printf("%s\n", s);
  rainmath_free_string(s);
  return 0;
}
