# Design

Running programs, signals, the environment and the machine, over the runtime's calls in `Os`. Nothing here talks to the system by another way.

| file | what |
| --- | --- |
| `process/launch.rn` | what every program about to start is checked for, and the two kinds of error it can give |
| `process.rn` | `Process`, `Status`, `ProcessResult` |
| `process/pipe.rn` | `Process::Pipe` |
| `signal.rn` | `Signal`, `Watcher` |
| `env.rn` | `Env`, `ENV`, `ARGV` |
| `system.rn` | `System` |

## Numbers

A process id is 1 to 2^31 - 1, a signal 0 to 64, a descriptor 0 to 2^31 - 1. Anything else is refused in Rain, before the system can cut it to 32 bits or read it as "everyone". For descriptors that matters in `Pipe.from_descriptor`: 4294967296 would be standard input, so it makes a closed pipe instead.

`Process.signal` and `Process.exists?` with a number are only as good as the number: the process may have ended and another may have got it. `Process#signal` has no such gap (below), and its comments say to use it.

## One child, one end

A child's number stays its own until its parent takes its status; then the system may give it to another process. So taking the status (`reap`) and everything that uses the number (sending a signal, opening the descriptor that says when it ends) happen under one lock, and `reap` comes first each time. After a status was taken it's kept, and the system is never asked about that number again.

`reap` never waits, so the lock is held only for a call or two. Waiting happens outside it: each fiber that waits gets its own descriptor from `Os.process_exit_fd`, since the scheduler lets one fiber wait on a descriptor, and when it wakes takes the lock and looks. If the system gives no descriptor, or says "ended" a moment before the status is there, it looks again after 1, 2, 4 ... 32 ms.

A signal to a child that has ended is an error ("No such process"), whether or not the child had been waited for.

`finalize` closes the pipes and looks once. A child that's still running then is left alone, and is a zombie from its end until this program's.

## A pipe is closed when nobody uses it

A descriptor's number is free the moment it's closed, and the next file opened gets it. A fiber waiting to read the old one would read the new one's bytes. So one atomic number holds three bits: a fiber is reading, a fiber is writing, closed. Reading and writing set their bit for as long as they need the descriptor. `close` sets its own, and whoever leaves "closed and nobody using it" behind closes the descriptor. That happens once, since no bit can be set after "closed".

What another fiber sees when a pipe is closed under it: `Closed stream`. The system doesn't wake a fiber that waits on a descriptor somebody closed (tried on macOS: it waits forever), and `Scheduler.unpark` doesn't wake one waiting in `Net` either. So a waiting fiber looks up now and then: after 1 ms, then twice as long each time, up to 256 ms. The descriptor may therefore stay open up to about a quarter of a second after `close` returned, if a fiber was waiting on it, and a child reading from it sees the end that much later. An idle pipe costs four wakings a second. *Not taken:* a second fiber in a scope that waits for a wake while the first waits for the descriptor. It would be immediate, but costs two fibers per wait. A call in `Net` that wakes who waits on a descriptor would replace all this.

A second fiber that reads while one is reading gets an error of kind `Busy`, and so does a second writer. SPEC lets two fibers waiting on one socket panic (R0109); an error does here, and it also covers the case where neither has to wait but their bytes would mix.

`unread` gives back up to what the last read returned, so the pipe keeps a copy of the last piece it got from the system (64 KB at most) and two marks in it. Reading the end changes neither.

Descriptors 0 to 2 are read only when `Os.fd_ready` says that won't keep the thread. Writing to them can.

## Starting programs

`child_environment` checks all that a program is given and makes the `NAME=value` list, for `start`, `run` and `exec` alike. A reason of ours shows the command the way `IoError.from_errno` does by taking that message and replacing its last part, since the method that escapes is private to `IoError`. When this moves into std, making that one drop-private would be simpler.

An empty command is "No such file or directory" for all three (`Os.process_exec` alone says "Permission denied").

`run` is one call of the runtime. With `tee` it's `start`, one fiber writing the input and one for each output, each reading to its end; then the child's end is waited for *without* closing its input, because it may close its outputs and go on reading. After that the input is closed, which frees the writing fiber if a program the child left behind still holds the pipe. `tee` shows and keeps whatever `capture` says.

`partial_char` goes back over at most three bytes to the last that isn't a continuation byte, and says how many there are if RFC 3629 allows a character to go on from them. The tests check it by cutting text and arbitrary bytes everywhere: both parts decoded give the same as the whole.

## The environment

`Os` answers "" for a variable that's empty and for one that isn't there. An answer that isn't empty is proof enough, so the usual read is one call and no lock. For "" the second question ("is it set?") and another read happen under a lock that `set` and `delete` hold too. Code that calls `Os.env_set` itself goes around that lock.

A name that's empty, or holds `=` or NUL, is never set. `keys` leaves out what isn't a variable: whoever starts a program can give it entries without `=` or without a name, and `ENV.keys.each { |k| ENV[k] }` must not panic for that. (Tried with such a block, and with one name twice: the first counts, and deleting removes both.)

`to_h` and `keys` ask about each name, and each time the system goes through all of them. For 4,000 variables that's 7 ms. A call in `Os` for all names and values at once would make it linear.

## Signals

`watch` checks every signal before the system hears of one, and passes each once. A cancelled fiber takes no signal, so none is lost.

## Speed

A small program of its own, release build, macOS on an M-series Mac in use, 70 variables, best of 7 rounds:

| what | time | the runtime's call alone |
| --- | --- | --- |
| `ENV.fetch`, set | 73 ns | 72 ns |
| `ENV.fetch`, not set | 145 ns | |
| `Process.run("/bin/echo", ["hello"])` | 0.68 ms | 0.67 ms |
| `Process.start` echo, read, wait | 0.69 ms | |
| a line to `cat` and back | 6.3 µs | |
| 64 MB read from `head -c` | 9.9 ms | |

---

`BRIEF6.md`, `PART.md`, `API.txt`, `BEHAVIOUR.md` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared6` held those files of Rain it was allowed to read. None of them is part of the library, and files and private types have other names here than when it was written.
