# runtime

The Rain runtime: allocator interface, fiber scheduler, event loop (epoll/kqueue) and panic handling, as a thin Rust/C shim plus Rain code. Lands in M5 (allocator, panics) and M9 (fibers, event loop). The compiler never assumes fibers or the event loop; they live here.
