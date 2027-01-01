# Calls the Rain library from Python through ctypes. Run
# `rain build --lib` first, then `python3 main.py`.
import ctypes
import pathlib
import sys

lib_dir = pathlib.Path(__file__).parent / "lib"
name = "librainmath.dylib" if sys.platform == "darwin" else "librainmath.so"
rain = ctypes.CDLL(str(lib_dir / name))

# The signatures from lib/rainmath.h.
rain.rainmath_add.argtypes = [ctypes.c_int64, ctypes.c_int64]
rain.rainmath_add.restype = ctypes.c_int64
rain.rainmath_fib.argtypes = [ctypes.c_int64]
rain.rainmath_fib.restype = ctypes.c_int64
rain.rainmath_is_prime.argtypes = [ctypes.c_int64]
rain.rainmath_is_prime.restype = ctypes.c_bool
rain.rainmath_mean.argtypes = [ctypes.POINTER(ctypes.c_double), ctypes.c_int64]
rain.rainmath_mean.restype = ctypes.c_double
rain.rainmath_greet.argtypes = [ctypes.c_char_p]
rain.rainmath_greet.restype = ctypes.c_void_p
rain.rainmath_free_string.argtypes = [ctypes.c_void_p]

print("add(2, 3) =", rain.rainmath_add(2, 3))
print("fib(50) =", rain.rainmath_fib(50))
print("is_prime(97) =", rain.rainmath_is_prime(97))
values = (ctypes.c_double * 3)(1.5, 2.5, 6.0)
print("mean = %.2f" % rain.rainmath_mean(values, 3))
p = rain.rainmath_greet("Python".encode())
print(ctypes.cast(p, ctypes.c_char_p).value.decode())
rain.rainmath_free_string(p)
