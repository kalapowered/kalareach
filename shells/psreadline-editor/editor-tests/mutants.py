# The mutant rows of the patched editor's reader. One text substitution per row.
# A row runs ONLY its named case in a program built from the mutated text. The verdict of a row is one of:
#   KILLED     the named case has a failed result, the failure is an xUnit assertion, and the innermost frame of the test
#              assembly lies inside the named case's own method. The adapter prints the type of every other exception before
#              the message ("System.X : text") and shows the frames of the code that threw above the test code, but hides
#              the frames of the assertion itself; so an assertion is a message with no such prefix whose first frame is test code.
#   SET-UP     the named case failed by an assertion that stands in a fixture helper or in a helper method of the cases
#   ERROR      the named case failed by another exception; a case with several results (a theory) reads ERROR when any
#              of its results is an error, else KILLED when any is a kill
#   SURVIVED   the named case passed
#   NOT-RUN    no result of the named case ran
#   NOT-BUILT  the mutated program does not build, or the row's text did not match exactly once
# The unmutated baseline must be green, with a Passed result for every named case, else the run stops before any row.
# The exit code is 0 only when every row is KILLED, and 2 when the baseline is not green or a row id on the command line is
# unknown (nothing runs then). The rows named in DEFENSIVE are counted apart from the kills.
# Nothing here signals a process or removes a file: the mutants only change the reader's logic in the test process,
# and the driver never removes anything (it overwrites the five mutable files in one mutant copy).
#   usage (after . env.sh <work folder>): python3 -I mutants.py <patched build tree> <mutant tree> <log> [row ids...]
#   the driver's own checks (made-up results for each verdict, the case-name and frame edge cases and the baseline test):
#   python3 -I mutants.py --self-check
# The patched build tree is the one that make-green.sh made (<work folder>/green). The mutant tree is a copy of it that this
# driver makes in a folder that does not exist yet and then overwrites in place; the cases are the files beside this script.
# The log begins with the SHA-256 of each patched source file of the tree that it runs, of the cases and of the project file,
# and ends with the three counts (killed, limit, not built) and the name of every row that is not killed.
# A row counts as a limit only where this file's ROWS name it so; no row does.
import difflib, hashlib, os, re, shutil, subprocess, sys

HERE = os.path.dirname(os.path.abspath(__file__))
WORK = os.path.abspath(sys.argv[1]) if len(sys.argv) > 3 else ""
MUT = os.path.abspath(sys.argv[2]) if len(sys.argv) > 3 else ""
K = "PSReadLine/KalaReachReader.cs"
R = "PSReadLine/ReadLine.cs"
FILES = ["PSReadLine/ReadLine.cs", "PSReadLine/CharMap.cs", "PSReadLine/ConsoleLib.cs", "PSReadLine/KalaReachReader.cs", "PSReadLine/PSReadLine.csproj"]

def S(f, old, new):
    return (f, old, new)

ROWS = [
 ("MW1", "K1", "the bound gives the right back: Stopping to Waiting at the bound (the rollback)", [S(K,
   "            _krSeamReader?.Invoke(\"bound\");\n            return Volatile.Read(ref _krState) == KrIdle && !_closingWaitHandle.WaitOne(0);",
   "            _krSeamReader?.Invoke(\"bound\");\n            if (Interlocked.CompareExchange(ref _krState, KrWaiting, KrStopping) == KrStopping)\n            {\n                return false;\n            }\n            return Volatile.Read(ref _krState) == KrIdle && !_closingWaitHandle.WaitOne(0);")]),
 ("MW1b", "P7a", "the bound gives the right back: Stopping to Waiting at the bound (the rollback)", [S(K,
   "            _krSeamReader?.Invoke(\"bound\");\n            return Volatile.Read(ref _krState) == KrIdle && !_closingWaitHandle.WaitOne(0);",
   "            _krSeamReader?.Invoke(\"bound\");\n            if (Interlocked.CompareExchange(ref _krState, KrWaiting, KrStopping) == KrStopping)\n            {\n                return false;\n            }\n            return Volatile.Read(ref _krState) == KrIdle && !_closingWaitHandle.WaitOne(0);")]),
 ("MW2", "K2", "a cancel does not mark a thread that is Reading (it waits for it to leave Reading, up to the bound)", [S(K,
   "if (cancel && (word == KrWaiting || word == KrReading))",
   "if (cancel && word == KrWaiting)")]),
 ("MW3", "K2", "the key helper does not read the word after the console's answer", [S(K,
   "return KalaReachKeyAvailableRaw() && Volatile.Read(ref _krState) != KrStopping;",
   "return KalaReachKeyAvailableRaw();")]),
 ("MW4", "K3", "the thread that holds keys does not go Stopping to Done after the cancel", [S(R,
   "Interlocked.CompareExchange(ref _krState, KrDone, KrStopping);",
   "")]),
 ("MW5", "K3", "the DONE publication asks the checked helper (false in Stopping) and not the raw query", [S(R,
   "(_charMap.HoldsInput || KalaReachKeyAvailableRaw()) ? 1 : 0",
   "(_charMap.HoldsInput || KalaReachKeyAvailable()) ? 1 : 0")]),
 ("MW6", "K4", "a cancel does not withdraw an ask", [S(K,
   "                        // A stale wake will find Idle and wait again.\n                        if (Interlocked.CompareExchange(ref _krState, KrIdle, KrAsked) == KrAsked)",
   "                        // A stale wake will find Idle and wait again.\n                        if (!cancel && Interlocked.CompareExchange(ref _krState, KrIdle, KrAsked) == KrAsked)")]),
 ("MW7", "K5", "the thread leaves Stopping without a hint to the reader", [S(K,
   "if (Interlocked.CompareExchange(ref _krState, KrIdle, KrStopping) == KrStopping)\n            {\n                _krRequest.Set();\n            }",
   "Interlocked.CompareExchange(ref _krState, KrIdle, KrStopping);")]),
 ("MW8", "G10", "the guard does not count Stopping", [S(K,
   "if (first == KrReading || first == KrStopping || first == KrClosed)",
   "if (first == KrReading || first == KrClosed)")]),
 ("MW9", "K2", "the thread whose Reading to Waiting compare-and-swap fails does not leave Stopping", [S(K,
   "or the console closes.\n                    KalaReachLeaveStopping();\n                    return false;",
   "or the console closes.\n                    return false;")]),
 ("MW10", "K1", "the thread that finds Stopping at its wake does not leave it", [S(K,
   "if (state == KrStopping)\n                    {\n                        KalaReachLeaveStopping();\n                        return false;\n                    }",
   "if (state == KrStopping)\n                    {\n                        return false;\n                    }")]),
 ("MW11", "K6", "the bound ends a cancel with the right standing: no new word is read after a failed swap from Asked", [S(K,
   "if (clock.ElapsedMilliseconds >= _krParkBoundMs && (!cancel || Volatile.Read(ref _krState) == KrStopping))",
   "if (clock.ElapsedMilliseconds >= _krParkBoundMs)")]),
 ("MW17", "K9", "the cancel's exchange is a swap that expects Waiting (the cancel is kept by a thread that changes the word at every pass)", [S(K,
   "switch (Interlocked.Exchange(ref _krState, KrStopping))",
   "switch (Interlocked.CompareExchange(ref _krState, KrStopping, KrWaiting))")]),
 ("MW18", "K10", "the cancel's exchange replaced Done and the restore is left out for Done", [S(K,
   "                case KrDone:\n                    Interlocked.CompareExchange(ref _krState, KrDone, KrStopping);\n",
   "                case KrDone:\n")]),
 ("MW19", "K11", "the cancel's exchange replaced Closed and the restore is left out for Closed", [S(K,
   "                case KrClosed:\n                    Interlocked.CompareExchange(ref _krState, KrClosed, KrStopping);\n",
   "                case KrClosed:\n")]),
 ("MO1", "G11", "the guard answers a call from another thread during a serve as it answers the serve's own thread", [S(K,
   "if (owner != 0 && owner != Environment.CurrentManagedThreadId)",
   "if (false)")]),
 ("MO2", "P17", "the park does not refuse a call from another thread", [S(K,
   "if (Volatile.Read(ref _krServeOwner) != Environment.CurrentManagedThreadId)",
   "if (false)")]),
 ("MO3", "L15", "the serve does not record its thread", [S(K,
   "            Volatile.Write(ref _krServeOwner, Environment.CurrentManagedThreadId);\n",
   "")]),
 ("MO4", "L18", "the serve does not clear its thread at its end", [S(K,
   "                Volatile.Write(ref _krServeOwner, 0);\n",
   "")]),
 ("MW20", "K6", "the withdraw of an ask is an exchange to Idle that does not expect Asked (it overwrites the right that the thread took)", [S(K,
   "                        // A stale wake will find Idle and wait again.\n                        if (Interlocked.CompareExchange(ref _krState, KrIdle, KrAsked) == KrAsked)",
   "                        // A stale wake will find Idle and wait again.\n                        if (Interlocked.Exchange(ref _krState, KrIdle) == KrAsked)")]),
 ("MW17b", "K7", "the cancel's exchange is a swap that expects Waiting (the cancel is kept by a thread that changes the word at every pass)", [S(K,
   "switch (Interlocked.Exchange(ref _krState, KrStopping))",
   "switch (Interlocked.CompareExchange(ref _krState, KrStopping, KrWaiting))")]),
 ("MW21", "K8", "the cancel's exchange is a swap that expects Reading (a thread that already moved on keeps the right and its keys)", [S(K,
   "switch (Interlocked.Exchange(ref _krState, KrStopping))",
   "switch (Interlocked.CompareExchange(ref _krState, KrStopping, KrReading))")]),
 ("MS2", "P3", "the thread reads on a hint without the compare-and-swap from Asked", [S(R,
   "if (Interlocked.CompareExchange(ref _krState, KrReading, KrAsked) != KrAsked)\n                    {\n                        continue;\n                    }",
   "Volatile.Write(ref _krState, KrReading);")]),
 ("MS3", "P12", "the head of the wait never asks the thread", [S(K,
   "KalaReachAsk();\n            _krSeamReader?.Invoke(\"head\");",
   "_krSeamReader?.Invoke(\"head\");")]),
 ("MS4", "P3", "park ignores Asked", [S(K,
   "if (Interlocked.CompareExchange(ref _krState, KrIdle, KrAsked) == KrAsked)\n                        {\n                            return !_closingWaitHandle.WaitOne(0);\n                        }\n                        break;",
   "return true;")]),
 ("MS5", "P10", "the closing wake of the thread also sets the key-read handle", [S(R,
   "Interlocked.Exchange(ref _krState, KrClosed);\n                    }\n                    break;",
   "Interlocked.Exchange(ref _krState, KrClosed);\n                    }\n                    _keyReadWaitHandle.Set();\n                    break;")]),
 ("MS6", "P8", "a stop hint is read as the state: handle 2 sets Idle", [S(K,
   "if (state != KrWaiting || id != 0)\n                    {\n                        continue; // a hint for a state it does not belong to\n                    }",
   "if (id == 2)\n                    {\n                        Interlocked.Exchange(ref _krState, KrIdle);\n                        return false;\n                    }\n                    if (state != KrWaiting || id != 0)\n                    {\n                        continue; // a hint for a state it does not belong to\n                    }")]),
 ("MS7", "P1", "the reader's take of Done never makes it Idle", [S(K,
   "return Interlocked.CompareExchange(ref _krState, KrIdle, KrDone) == KrDone;",
   "return false;")]),
 ("MS8", "P5", "the park body is return true", [S(K,
   "return s.KalaReachParkCore();",
   "return true;")]),
 ("MS9", "P6", "the thread takes the console handle before it reads the state", [S(K,
   "                    int state = Volatile.Read(ref _krState);\n                    if (state == KrClosed)",
   "                    if (id == 0)\n                    {\n                        Volatile.Write(ref _krState, KrReading);\n                        if (_console.KeyAvailable)\n                        {\n                            return true;\n                        }\n                        break;\n                    }\n                    int state = Volatile.Read(ref _krState);\n                    if (state == KrClosed)")]),
 ("MS10", "P13", "park ignores a nested read", [S(K,
   "if (Volatile.Read(ref _krReads) != 1 || Volatile.Read(ref _krServing) != 1)",
   "if (Volatile.Read(ref _krServing) != 1)")]),
 ("MS11", "P7c", "the bound passes with the console closing and the park returns true", [S(K,
   "return Volatile.Read(ref _krState) == KrIdle && !_closingWaitHandle.WaitOne(0);",
   "return true;")]),
 ("MG1", "G1", "the guard's second read of the state is dropped", [S(K,
   "return second == first && second != KrReading ? 0 : 1;",
   "return 0;")]),
 ("MG3", "G2", "the guard ignores the state", [S(K,
   "if (first == KrReading || first == KrStopping || first == KrClosed)",
   "if (false)")]),
 ("MG4", "G3", "the guard skips the console peek", [S(K,
   "if (peek == null || peek())",
   "if (peek == null)")]),
 ("MG5", "G4", "the guard drops the queue term", [S(K,
   "if (_queuedKeys.Count > 0)",
   "if (false)")]),
 ("MG6", "G5", "the guard drops the map flag", [S(K,
   "if (Volatile.Read(ref _krMapPending) != 0)",
   "if (false)")]),
 ("MG6b", "G5", "the map flag is published from InEscapeSequence", [
   S(K, "Volatile.Write(ref _krMapPending, _charMap.HoldsInput ? 1 : 0);", "Volatile.Write(ref _krMapPending, _charMap.InEscapeSequence ? 1 : 0);"),
   S(R, "(_charMap.HoldsInput || KalaReachKeyAvailableRaw()) ? 1 : 0", "(_charMap.InEscapeSequence || KalaReachKeyAvailableRaw()) ? 1 : 0")]),
 ("MG7", "G7", "the console filter counts a key-up", [S(K,
   "return vk == 0x12 && ch != 0;",
   "return true;")]),
 ("MG7b", "G12", "the console filter ignores the character of a modifier key-down", [S(K,
   "return ch != 0 || !((vk >= 0x10 && vk <= 0x12) || vk == 0x14 || vk == 0x90 || vk == 0x91);",
   "return !((vk >= 0x10 && vk <= 0x12) || vk == 0x14 || vk == 0x90 || vk == 0x91);")]),
 ("MG7c", "G13", "the console filter ignores the character of a modifier key-down", [S(K,
   "return ch != 0 || !((vk >= 0x10 && vk <= 0x12) || vk == 0x14 || vk == 0x90 || vk == 0x91);",
   "return !((vk >= 0x10 && vk <= 0x12) || vk == 0x14 || vk == 0x90 || vk == 0x91);")]),
 ("MG7d", "G14", "the guard does not count a thread that is Reading (a request is served during the hold)", [S(K,
   "if (first == KrReading || first == KrStopping || first == KrClosed)",
   "if (first == KrStopping || first == KrClosed)"), S(K,
   "return second == first && second != KrReading ? 0 : 1;",
   "return second == first ? 0 : 1;")]),
 ("MG8", "G7", "the console filter ignores key-downs", [S(K,
   "return ch != 0 || !((vk >= 0x10 && vk <= 0x12) || vk == 0x14 || vk == 0x90 || vk == 0x91);",
   "return false;")]),
 ("MG10", "G8", "the console's key-available term is dropped from the Done publish", [S(R,
   "(_charMap.HoldsInput || KalaReachKeyAvailableRaw()) ? 1 : 0",
   "_charMap.HoldsInput ? 1 : 0")]),
 ("M1", "L3", "the request event is not in the wait array", [S(R,
   "_krRequestKeyWaitHandles = new WaitHandle[] {_keyReadWaitHandle, _closingWaitHandle, _krRequest};",
   "_krRequestKeyWaitHandles = new WaitHandle[] {_keyReadWaitHandle, _closingWaitHandle};")]),
 ("M2", "L3", "a request ends the wait", [S(R,
   "if (idleClock.ElapsedMilliseconds < 300)\n                            {\n                                continue;\n                            }\n                            handleId = WaitHandle.WaitTimeout;",
   "")]),
 ("M5", "L2", "a request restarts the idle clock: idle never ticks under requests", [S(R,
   "if (idleClock.ElapsedMilliseconds < 300)\n                            {\n                                continue;\n                            }\n                            handleId = WaitHandle.WaitTimeout;",
   "idleClock.Restart();\n                            continue;")]),
 ("M5b", "L1", "a deferral sets the request event again", [S(K,
   "if (KalaReachInputPending() != 0)\n            {\n                return;\n            }",
   "if (KalaReachInputPending() != 0)\n            {\n                _krRequest.Set();\n                return;\n            }")]),
 ("M5c", "L7", "a key with an expired deadline: the tick runs first", [S(R,
   "? WaitHandle.WaitAny(_singleton._krRequestKeyWaitHandles, Math.Max(0, 300 - (int)idleClock.ElapsedMilliseconds))",
   "? (idleClock.ElapsedMilliseconds >= 300 ? WaitHandle.WaitTimeout : WaitHandle.WaitAny(_singleton._krRequestKeyWaitHandles, Math.Max(0, 300 - (int)idleClock.ElapsedMilliseconds)))")]),
 ("M5e", "L8", "eligibility ignores a cancellation", [S(K,
   "&& Volatile.Read(ref _krState) != KrClosed\n                && !_cancelReadCancellationToken.IsCancellationRequested;",
   "&& Volatile.Read(ref _krState) != KrClosed;")]),
 ("MT", "L10", "eligibility ignores the count of active reads", [S(K,
   "                && Volatile.Read(ref _krReads) == 1\n",
   "")]),
 ("MN1", "L9", "the loop asks only at its first head", [
   S(R, "var idleClock = Stopwatch.StartNew();", "var idleClock = Stopwatch.StartNew();\n            bool krHeaded = false;"),
   S(R, "if (kr && _singleton.KalaReachHead(topLevel))", "if (kr && !krHeaded && (krHeaded = true) && _singleton.KalaReachHead(topLevel))")]),
 ("MST1", "S1", "the stamp is left 0", [S(K,
   "stamp = Stopwatch.GetTimestamp();   // the statement after the read returns",
   "stamp = 0;")]),
 ("MST2", "S2", "Ticks is read at consumption", [
   S(K, "public long Ticks { get; }", "public long Ticks { get { return Stopwatch.GetTimestamp(); } }"),
   S(K, "Ticks = ticks;", "_ = ticks;")]),
 ("MST3", "S3", "no wake after a faulted read", [S(K,
   "                PSConsoleReadLine.KalaReachWakeSingleton();\n                if (ended)",
   "                if (error == null)\n                {\n                    PSConsoleReadLine.KalaReachWakeSingleton();\n                }\n                if (ended)")]),
 ("MST4", "S4", "the stamp is taken through the pool", [S(K,
   "stamp = Stopwatch.GetTimestamp();   // the statement after the read returns",
   "stamp = Task.Run(() => Stopwatch.GetTimestamp()).Result;")]),
 ("MST5", "S5", "the thread reads on after the end of the stream", [S(K,
   "                if (ended)\n                {\n                    return;\n                }",
   "")]),
 ("MST6", "S6", "the thread never ends at the detach", [S(K,
   "if (_detached)\n                    {",
   "if (false)\n                    {")]),
 ("MST7", "S7", "the thread reads only when the consumer asks", [S(K,
   "full = _queued >= _capacity;",
   "full = _chunks.Count > 0;")]),
 ("MST8", "S8", "the first chunk after a full queue carries its own moment, not the moment the queue became full", [S(K,
   "long ticks = _fullSince != 0 ? _fullSince : stamp;",
   "long ticks = stamp;")]),
 ("MST9", "S8", "the queue is not bounded", [S(K,
   "full = _queued >= _capacity;",
   "full = false;")]),
 ("MST10", "S6", "the thread is a foreground thread", [S(K,
   "{ IsBackground = true, Name = \"KalaReach stamped reader\" }",
   "{ IsBackground = false, Name = \"KalaReach stamped reader\" }")]),
 ("MP1", "P14", "park accepts no active read", [S(K,
   "if (Volatile.Read(ref _krReads) != 1 || Volatile.Read(ref _krServing) != 1)",
   "if (Volatile.Read(ref _krReads) > 1 || Volatile.Read(ref _krServing) != 1)")]),
 ("MP2", "P15", "park ignores whether a request is being served", [S(K,
   "if (Volatile.Read(ref _krReads) != 1 || Volatile.Read(ref _krServing) != 1)",
   "if (Volatile.Read(ref _krReads) != 1)")]),
 ("MP3", "P16", "the park from Asked succeeds although the console closes", [S(K,
   "if (Interlocked.CompareExchange(ref _krState, KrIdle, KrAsked) == KrAsked)\n                        {\n                            return !_closingWaitHandle.WaitOne(0);\n                        }",
   "if (Interlocked.CompareExchange(ref _krState, KrIdle, KrAsked) == KrAsked)\n                        {\n                            return true;\n                        }")]),
 ("MP4", "P2", "park from Idle returns false", [S(K,
   "                    case KrIdle:\n                    case KrDone:\n                        return !_closingWaitHandle.WaitOne(0);",
   "                    case KrIdle:\n                        return false;\n                    case KrDone:\n                        return !_closingWaitHandle.WaitOne(0);")]),
 ("MP5", "P4", "park while Reading returns true", [S(K,
   "                    case KrReading:\n                        // Only the park gets here (a cancel in Reading is the exchange above): it waits for the thread to leave\n                        // Reading, up to the bound, and revokes nothing.\n                        break;",
   "                    case KrReading:\n                        return true;")]),
 ("MP6", "P7b", "the park returns false when the thread acted first at the bound", [S(K,
   "return Volatile.Read(ref _krState) == KrIdle && !_closingWaitHandle.WaitOne(0);",
   "return false;")]),
 ("MP7", "P9", "park from Done takes the signal and leaves Idle", [S(K,
   "                    case KrIdle:\n                    case KrDone:\n                        return !_closingWaitHandle.WaitOne(0);",
   "                    case KrDone:\n                        Interlocked.Exchange(ref _krState, KrIdle);\n                        return !_closingWaitHandle.WaitOne(0);\n                    case KrIdle:\n                        return !_closingWaitHandle.WaitOne(0);")]),
 ("MP8", "P11", "a served launch that accepted a line does not end the read", [S(K,
   "if (_inputAccepted && _krWindows)\n            {\n                // The host's launch accepted",
   "if (false)\n            {\n                // The host's launch accepted")]),
 ("MP9", "P12", "the head asks only when it served nothing", [S(K,
   "KalaReachServe(topLevel);\n            if (Volatile.Read(ref _krState) == KrClosed)\n            {\n                return true;\n            }\n            KalaReachAsk();",
   "int krDeferredBefore = Volatile.Read(ref _krDeferred);\n            KalaReachServe(topLevel);\n            if (Volatile.Read(ref _krState) == KrClosed)\n            {\n                return true;\n            }\n            if (krDeferredBefore == 0)\n            {\n                KalaReachAsk();\n            }")]),
 ("MG9", "G9", "the wait loop asks the runtime's KeyAvailable and not the peek first", [S(K,
   "(see its note).\n                    if (KalaReachKeyAvailable())",
   "(see its note).\n                    if (_console.KeyAvailable)")]),
 ("ME1", "E1", "the patched paths run on a replaced console", [S(K,
   "{ return _krInput != null && ReferenceEquals(_console, _krPlatformConsole); }",
   "{ return _krInput != null; }")]),
 ("ML4", "L4", "eligibility ignores the top-level argument", [S(K,
   "return topLevel\n                && Volatile.Read(ref _krReads) == 1",
   "return Volatile.Read(ref _krReads) == 1")]),
 ("M5d", "L6", "the thread never hints a request that waits while it reads", [S(K,
   "if (Volatile.Read(ref _krDeferred) != 0)\n                {\n                    _krRequest.Set();\n                }",
   "if (false)\n                {\n                    _krRequest.Set();\n                }")]),
 ("M5f", "L5", "an exit by exception keeps the read count", [S(R,
   "if (kr)\n                {\n                    Interlocked.Decrement(ref _singleton._krReads);\n                }",
   "")]),
 ("MS12", "L5", "the ask writes Asked without the compare-and-swap from Idle", [S(K,
   "if (Interlocked.CompareExchange(ref _krState, KrAsked, KrIdle) != KrIdle)\n            {\n                return false;\n            }",
   "Volatile.Write(ref _krState, KrAsked);")]),
 ("ML6b", "L6b", "the serve runs on every head with no claim of the flag", [
   S(K, "if (Volatile.Read(ref _krDeferred) == 0 || !KalaReachEligible(topLevel))", "if (!KalaReachEligible(topLevel))"),
   S(K, "if (Interlocked.CompareExchange(ref _krDeferred, 0, 1) != 1)\n            {\n                return;\n            }", "Interlocked.Exchange(ref _krDeferred, 0);")]),
 ("ML11", "L11", "the event is generated without the in-thread arguments", [S(K,
   "extraData: null,\n                        processInCurrentThread: true, waitForCompletionInCurrentThread: false);",
   "extraData: null);")]),
 ("ML12", "L12", "the event is generated without the in-thread arguments", [S(K,
   "extraData: null,\n                        processInCurrentThread: true, waitForCompletionInCurrentThread: false);",
   "extraData: null);")]),
 ("ML13", "L13", "a request on the wait handle serves directly", [S(R,
   "the head of the next pass serves it.\n",
   "the head of the next pass serves it.\n                            _singleton.KalaReachServe(topLevel);\n")]),
 ("ML14", "L14", "a nested read serves the request", [S(K,
   "                && Volatile.Read(ref _krReads) == 1\n                && Volatile.Read(ref _krServing) == 0\n",
   "")]),
 ("MR1", "L16", "no subscriber check: a request is claimed whatever listens", [S(K,
   "if (events == null || !KalaReachHasRequestAction(events))",
   "if (events == null)")]),
 ("MR2", "L19", "the token does not die at the end of its serve", [S(K,
   "Interlocked.Exchange(ref token.State, KalaReachRequestToken.Dead) == KalaReachRequestToken.Taken",
   "Volatile.Read(ref token.State) == KalaReachRequestToken.Taken")]),
 ("MR3", "L19", "the token is good on any thread", [S(K,
   "return t != null && t.Owner == Environment.CurrentManagedThreadId\n                && Interlocked",
   "return t != null\n                && Interlocked")]),
 ("MR4", "L19", "the token can be taken twice", [S(K,
   "Interlocked.CompareExchange(ref t.State, KalaReachRequestToken.Taken, KalaReachRequestToken.Live) == KalaReachRequestToken.Live",
   "Volatile.Read(ref t.State) != KalaReachRequestToken.Dead")]),
 ("MR5", "L15", "a request whose action did not take the token is not armed again", [S(K,
   "{\n                    Volatile.Write(ref _krRetryWait, 1);\n                    Interlocked.Exchange(ref _krDeferred, 1);\n                }\n                else",
   "{\n                    Volatile.Write(ref _krRetryWait, 1);\n                }\n                else")]),
 ("MR6", "L17", "no limit on the re-arms", [S(K,
   "<= KrRearmLimit)",
   "<= 1000000)")]),
 ("MR8", "L18", "a stopped pipeline is swallowed as an ordinary error", [S(K,
   "                    stopped = true;\n",
   "")]),
 ("MR9", "L14b", "work that arrives during a serve does not get its hint again", [S(K,
   "if (newWork)",
   "if (false && newWork)")]),
 ("MR10", "L15b", "a serve that ends in an accepted line drops the request instead of keeping it", [S(K,
   "else if (Interlocked.Increment(ref _krUntaken) <= KrRearmLimit)",
   "else if (!_inputAccepted && Interlocked.Increment(ref _krUntaken) <= KrRearmLimit)")]),
 ("MR11", "L20", "a stop of the read does not withdraw the key thread", [S(K,
   "                KalaReachWithdraw(cancel: true);\n                throw new OperationCanceledException();",
   "                throw new OperationCanceledException();")]),
 ("MR12", "L21", "a stop of the read does not withdraw the key thread", [S(K,
   "                KalaReachWithdraw(cancel: true);\n                throw new OperationCanceledException();",
   "                throw new OperationCanceledException();")]),
 ("MR13", "L22", "a stop after the action took the token does not keep the request", [S(K,
   "                if (stopped)\n                {\n                    // A stop gives the request one outcome",
   "                if (stopped && !taken)\n                {\n                    // A stop gives the request one outcome")]),
 ("MR14", "L18", "a stopped serve counts toward the re-arm limit", [S(K,
   "                if (stopped)\n                {\n                    // A stop gives the request one outcome",
   "                if (stopped) { Interlocked.Increment(ref _krUntaken); }\n                if (stopped)\n                {\n                    // A stop gives the request one outcome")]),
 ("MR15", "L24", "a re-armed request is not held back until the next tick", [S(K,
   "                    Volatile.Write(ref _krRetryWait, 1);\n",
   "")]),
 ("MR16", "L25", "a re-armed request is not held back until the next tick", [S(K,
   "                    Volatile.Write(ref _krRetryWait, 1);\n",
   "")]),
 ("MR17", "L24", "the tick does not release a held-back retry", [S(R,
   "                        Volatile.Write(ref _singleton._krRetryWait, 0);   // the tick: a retry may be served at the next head\n",
   "")]),
 ("MST11", "S9", "the stamp of the full queue is dropped after one chunk (the rule before this round)", [S(K,
   "                    if (shortRead)\n                    {\n                        _fullSince = 0;\n                    }\n                    if (_fullSince == 0 && _queued >= _capacity)\n                    {\n                        _fullSince = stamp;\n                    }",
   "                    _fullSince = 0;\n                    if (_queued >= _capacity)\n                    {\n                        _fullSince = stamp;\n                    }")]),
 ("MST14", "S10", "a short read that fills the queue sets no stamp (the else of the clear, as before this round)", [S(K,
   "                    }\n                    if (_fullSince == 0 && _queued >= _capacity)",
   "                    }\n                    else if (_fullSince == 0 && _queued >= _capacity)")]),
 ("MST15", "S11", "the capacity check comes before the clear", [S(K,
   "                    if (shortRead)\n                    {\n                        _fullSince = 0;\n                    }\n                    if (_fullSince == 0 && _queued >= _capacity)\n                    {\n                        _fullSince = stamp;\n                    }",
   "                    if (_fullSince == 0 && _queued >= _capacity)\n                    {\n                        _fullSince = stamp;\n                    }\n                    if (shortRead)\n                    {\n                        _fullSince = 0;\n                    }")]),
 ("MST16", "S9", "a read at or above capacity always takes its own stamp (no test that none is held)", [S(K,
   "if (_fullSince == 0 && _queued >= _capacity)",
   "if (_queued >= _capacity)")]),
 ("MST12", "S9", "a short read does not release the full-queue stamp", [S(K,
   "                    if (shortRead)\n                    {\n                        _fullSince = 0;\n                    }",
   "                    if (false)\n                    {\n                        _fullSince = 0;\n                    }")]),
 ("MST13", "S9", "a read that fills its buffer counts as a short read", [S(K,
   "bool shortRead = data != null && data.Length < buffer.Length;",
   "bool shortRead = data != null && data.Length <= buffer.Length;")]),
 ("MK1", "G9b", "the head of the key thread asks the runtime's KeyAvailable", [S(R,
   "while (KalaReachKeyAvailable())\n            {\n                // _charMap is only guaranteed",
   "while (_console.KeyAvailable)\n            {\n                // _charMap is only guaranteed")]),
 ("MK1b", "G9d", "the batch loop asks the runtime's KeyAvailable", [S(R,
   "while (KalaReachKeyAvailable())\n            {\n                // _charMap is only guaranteed",
   "while (_console.KeyAvailable)\n            {\n                // _charMap is only guaranteed")]),
 ("MK2", "G9c", "the DONE publication asks the runtime's KeyAvailable", [S(R,
   "(_charMap.HoldsInput || KalaReachKeyAvailableRaw()) ? 1 : 0",
   "(_charMap.HoldsInput || _console.KeyAvailable) ? 1 : 0")]),
 ("MK3", "G9e", "the escape branch asks the runtime's KeyAvailable", [S(R,
   "if (KalaReachKeyAvailable())\n                        {\n                            _charMap.ProcessKey",
   "if (_console.KeyAvailable)\n                        {\n                            _charMap.ProcessKey")]),
]

# Rows that change a check which the owner test of the same function makes unreachable: no state of the product reaches them,
# so a case that kills them does so by a state the product never has. They are counted apart from the kills.
DEFENSIVE = {
 "MP1": "the park's own test that a read is active is unreachable: the mutant differs from the product only when no read is active, and a serve runs inside a read's frame, so the thread that owns a serve always has a read",
 "MP2": "the park's own test of a serve in progress is unreachable: the thread that owns a serve always has the serve counted",
}

# The adapter prints the type of every exception that is not an xUnit assertion before the message. The type's name may be
# generic: its brackets (angle or square) hold type names with commas, spaces and equals signs; outside them a name has no space.
GENERIC = r"[<\[][\w.+`,= <>\[\]-]*[>\]]"
NOT_ASSERT = re.compile(r"^[A-Za-z_](?:[\w.+`]|" + GENERIC + r")*(?:Exception|Error)(?:`\d+)?(?:" + GENERIC + r")? : ")
TEST_FILES = ("ReaderTests.cs", "Fixture.cs")
FRAME = re.compile(r"^\s+at (.+?)(?: in (.+?):line (\d+))?\s*$")
RESULT_LINE = re.compile(r"^  (Passed|Failed|Skipped) (\S+)")

def read(p):
    with open(p, encoding="utf-8-sig") as f:
        return f.read()

def write(p, s, bom):
    with open(p, "w", encoding="utf-8-sig" if bom else "utf-8", newline="") as f:
        f.write(s)

def sha256(p):
    with open(p, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()

def has_bom(p):
    with open(p, "rb") as f:
        return f.read(3) == b"\xef\xbb\xbf"

def reset_files():
    for f in FILES:
        shutil.copyfile(WORK + "/" + f, MUT + "/" + f)
    for f in ["Fixture.cs", "ReaderTests.cs", "KalaReach.Tests.csproj", "nuget.config"]:
        shutil.copyfile(HERE + "/" + f, MUT + "/kr-test/" + f)

def run_case(case_ids):
    flt = "|".join("FullyQualifiedName~.%s_" % c for c in case_ids)
    cmd = ["dotnet", "test", "--no-restore", "--filter", flt, "--blame-hang-timeout", "120s", "--logger", "console;verbosity=normal"]
    p = subprocess.run(cmd, cwd=MUT + "/kr-test", stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace", timeout=900)
    return p.returncode, p.stdout

def parse(out):
    """Return one dict per case result: status, fqn, the first message line, and the stack frames as (text, file, line)."""
    lines = out.split("\n")
    res = []
    i = 0
    while i < len(lines):
        m = RESULT_LINE.match(lines[i])
        if m:
            r = {"status": m.group(1), "fqn": m.group(2), "msg": "", "frames": []}
            if r["status"] == "Failed":
                j = i + 1
                while j < len(lines) and not RESULT_LINE.match(lines[j]) and not lines[j].startswith("Test Run") and not lines[j].startswith("Failed!") and not lines[j].startswith("Passed!"):
                    if "Error Message:" in lines[j] and j + 1 < len(lines):
                        r["msg"] = lines[j + 1].strip()
                    fm = FRAME.match(lines[j])
                    if fm:
                        r["frames"].append((fm.group(1), os.path.basename(fm.group(2)) if fm.group(2) else "", fm.group(3) or ""))
                    j += 1
            res.append(r)
        i += 1
    return res

def one_verdict(r):
    """The verdict of one failed result and a detail text."""
    method = r["fqn"].split("(")[0].split(".")[-1]
    msg, frames = r["msg"], r["frames"]
    first = "%s | %s" % (msg[:140], method[:60])
    if NOT_ASSERT.match(msg):
        return "ERROR", "an exception that is no assertion | " + first
    if not frames:
        return "ERROR", "no stack frame | " + first
    if not frames[0][1] in TEST_FILES:
        return "ERROR", "a frame of the product or the runtime stands above the test code (%s) | %s" % (frames[0][0][:70], first)
    text, fname, line = frames[0]
    if fname == "Fixture.cs":
        return "SET-UP", "Fixture.cs:%s in %s | %s" % (line, text.split("(")[0].split(".")[-1], first)
    if ("." + method + "(") in text or ("<" + method + ">") in text:
        return "KILLED", "ReaderTests.cs:%s | %s" % (line, first)
    return "SET-UP", "ReaderTests.cs:%s in %s, a helper of the cases | %s" % (line, text.split("(")[0].split(".")[-1], first)

def classify(case, out):
    if "error CS" in out or "Build FAILED" in out or "Build failed" in out:
        errs = [l.strip() for l in out.split("\n") if "error CS" in l][:2]
        return "NOT-BUILT", "; ".join(errs)
    res = parse(out)
    mine = [r for r in res if ("." + case + "_") in r["fqn"] and r["status"] in ("Passed", "Failed")]
    if not mine:
        return "NOT-RUN", "no result of the named case"
    failed = [r for r in mine if r["status"] == "Failed"]
    if not failed:
        return "SURVIVED", "%d result(s) Passed" % len(mine)
    kinds = [one_verdict(r) for r in failed]
    # A case with several results (a theory) reads ERROR when any result is an error, else KILLED when any is a kill.
    for want in ("ERROR", "KILLED", "SET-UP"):
        for k in kinds:
            if k[0] == want:
                return k
    return kinds[0]

def baseline_ok(cases, res):
    """The unmutated tree is green when no result failed or skipped and every named case has a Passed result."""
    bad = [r for r in res if r["status"] != "Passed"]
    missing = [c for c in cases if not any(("." + c + "_") in r["fqn"] and r["status"] == "Passed" for r in res)]
    return not bad and not missing, bad, missing

def made_up(status, name, msg="", frames=(), reflection=True):
    """A result block in the shape of the console logger's normal output; reflection False leaves out the runtime's own last frame."""
    s = "  %s KalaReach.Tests.Guard.%s [3 s]\n" % (status, name)
    if status == "Failed":
        s += "  Error Message:\n   %s\n  Stack Trace:\n" % msg
        for f in frames:
            s += "     at %s\n" % f
        if reflection:
            s += "   at System.Reflection.MethodBaseInvoker.InvokeWithNoArgs(Object obj, BindingFlags invokeAttr)\n"
    return s

def self_check():
    """One made-up result for each verdict and for the baseline test; exit 0 only when every check holds."""
    case_frame = "KalaReach.Tests.Guard.G1_a_case() in /m/kr-test/ReaderTests.cs:line 10"
    lam_frame = "KalaReach.Tests.Guard.<>c__DisplayClass0_0.<G1_a_case>b__0() in /m/kr-test/ReaderTests.cs:line 11"
    case13_frame = "KalaReach.Tests.Guard.G13_other_case() in /m/kr-test/ReaderTests.cs:line 40"
    other_lam_frame = "KalaReach.Tests.Guard.<>c__DisplayClass1_0.<G2_other>b__0() in /m/kr-test/ReaderTests.cs:line 31"
    longer_lam_frame = "KalaReach.Tests.Guard.<>c__DisplayClass2_0.<G1_a_case_more>b__0() in /m/kr-test/ReaderTests.cs:line 32"
    theory_frame = "KalaReach.Tests.Guard.G1_a_case(Double x, String y) in /m/kr-test/ReaderTests.cs:line 12"
    theory_a = 'G1_a_case(x: 1.5, y: "a.b")'
    theory_b = 'G1_a_case(x: 2.5, y: "c.d")'
    checks = [   # (name, wanted verdict, console output, the named case when it is not G1)
      ("KILLED", "KILLED", made_up("Failed", "G1_a_case", "state 3, wanted 1", [case_frame])),
      ("KILLED in a lambda of the case", "KILLED", made_up("Failed", "G1_a_case", "Assert.True() Failure", [lam_frame, case_frame])),
      ("SET-UP, a fixture helper", "SET-UP", made_up("Failed", "G1_a_case", "state 0, wanted 1", ["KalaReach.Tests.Machine.WaitState(Int32 state, Int32 ms) in /m/kr-test/Fixture.cs:line 328", case_frame])),
      ("SET-UP, a helper of the cases", "SET-UP", made_up("Failed", "G1_a_case", "x", ["KalaReach.Tests.Guard.Prime(Machine m) in /m/kr-test/ReaderTests.cs:line 5", case_frame])),
      ("ERROR, a typed exception", "ERROR", made_up("Failed", "G1_a_case", "System.NullReferenceException : Object reference not set", [case_frame])),
      ("ERROR, a frame of the product above the test code", "ERROR", made_up("Failed", "G1_a_case", "x", ["Microsoft.PowerShell.PSConsoleReadLine.Foo() in /m/PSReadLine/ReadLine.cs:line 9", case_frame])),
      ("SURVIVED", "SURVIVED", made_up("Passed", "G1_a_case")),
      ("SURVIVED, another case failed", "SURVIVED", made_up("Passed", "G1_a_case") + made_up("Failed", "G2_other", "x", ["KalaReach.Tests.Guard.G2_other() in /m/kr-test/ReaderTests.cs:line 20"])),
      ("NOT-RUN, no result of the case", "NOT-RUN", made_up("Passed", "G2_other")),
      ("NOT-RUN, the case skipped", "NOT-RUN", made_up("Skipped", "G1_a_case")),
      ("NOT-BUILT", "NOT-BUILT", "/m/kr-test/ReaderTests.cs(5,1): error CS1002: ; expected\nBuild FAILED.\n"),
      ("NOT-RUN, the first case against the thirteenth", "NOT-RUN", made_up("Passed", "G13_other_case")),
      ("SURVIVED, the thirteenth case failed", "SURVIVED", made_up("Passed", "G1_a_case") + made_up("Failed", "G13_other_case", "x", [case13_frame])),
      ("NOT-RUN, the thirteenth case against the first", "NOT-RUN", made_up("Failed", "G1_a_case", "x", [case_frame]), "G13"),
      ("SET-UP, a frame inside a lambda of another method", "SET-UP", made_up("Failed", "G1_a_case", "Assert.True() Failure", [other_lam_frame, case_frame])),
      ("SET-UP, a lambda of a method whose name starts with the case's", "SET-UP", made_up("Failed", "G1_a_case", "Assert.True() Failure", [longer_lam_frame, case_frame])),
      ("KILLED, a theory with parameters", "KILLED", made_up("Failed", theory_a, "state 3, wanted 1", [theory_frame])),
      ("KILLED, a theory with a parameter that holds no space", "KILLED", made_up("Failed", "G1_a_case(1.5)", "state 3, wanted 1", [theory_frame])),
      ("KILLED, a theory whose results all kill", "KILLED", made_up("Failed", theory_a, "x", [theory_frame]) + made_up("Failed", theory_b, "x", [theory_frame])),
      ("ERROR, a theory with a kill and then an error", "ERROR", made_up("Failed", theory_a, "x", [theory_frame]) + made_up("Failed", theory_b, "System.NullReferenceException : x", [theory_frame])),
      ("ERROR, a theory with an error and then a kill", "ERROR", made_up("Failed", theory_a, "System.NullReferenceException : x", [theory_frame]) + made_up("Failed", theory_b, "x", [theory_frame])),
      ("ERROR, a failure with no stack frame", "ERROR", made_up("Failed", "G1_a_case", "x", (), reflection=False)),
      ("ERROR, a generic type with a comma and a space", "ERROR", made_up("Failed", "G1_a_case", "Foo.BarException<Int32, String> : x", [case_frame])),
      ("ERROR, a generic type with equals signs", "ERROR", made_up("Failed", "G1_a_case", "Foo.BarError<T=Int32, U=List<String>> : x", [case_frame])),
      ("ERROR, a generic type in the runtime's own form", "ERROR", made_up("Failed", "G1_a_case", "System.Collections.Generic.KeyNotFoundException`1[[System.Int32, System.Private.CoreLib, Version=8.0.0.0, Culture=neutral, PublicKeyToken=7cec85d7bea7798e]] : x", [case_frame])),
      ("KILLED, an assertion message that holds a space before the word Error", "KILLED", made_up("Failed", "G1_a_case", "the reader said Error : x", [case_frame])),
    ]
    bad = 0
    for name, want, out, *rest in checks:
        got = classify(rest[0] if rest else "G1", out)[0]
        ok = got == want
        bad += 0 if ok else 1
        print("== self-check %s: %s%s" % (name, "ok" if ok else "FAIL, got ", "" if ok else got))
    green = parse(made_up("Passed", "G1_a_case") + made_up("Passed", "G2_other"))
    for name, cases, res, want in [
      ("baseline green", ["G1", "G2"], green, True),
      ("baseline with a failed result", ["G1"], parse(made_up("Failed", "G1_a_case", "x", [case_frame])), False),
      ("baseline with a case that did not run", ["G1", "G3"], green, False),
      ("baseline with a skipped result", ["G1"], parse(made_up("Passed", "G1_a_case") + made_up("Skipped", "G2_other")), False),
      ("baseline with the thirteenth case only", ["G1"], parse(made_up("Passed", "G13_other_case")), False),
    ]:
        got = baseline_ok(cases, res)[0]
        bad += 0 if got == want else 1
        print("== self-check %s: %s" % (name, "ok" if got == want else "FAIL"))
    print("== self-check %s" % ("all checks hold" if not bad else "%d check(s) FAIL" % bad))
    return 0 if not bad else 1

def main():
    if sys.argv[1:] == ["--self-check"]:
        sys.exit(self_check())
    if len(sys.argv) < 4:
        sys.exit("usage: python3 -I mutants.py <patched build tree> <mutant tree> <log> [row ids...]")
    logp = sys.argv[3]
    want = sys.argv[4:]
    unknown = [w for w in want if w not in {r[0] for r in ROWS}]
    if unknown:
        print("unknown row name(s): %s; nothing ran" % ", ".join(unknown), file=sys.stderr)
        sys.exit(2)
    if not os.path.isdir(WORK + "/PSReadLine"):
        sys.exit("no patched build tree at " + WORK)
    log = open(logp, "a", encoding="utf-8")
    def say(s):
        log.write(s + "\n"); log.flush()
    if not os.path.isdir(MUT):
        subprocess.run(["rsync", "-a", "--exclude", "bin/", "--exclude", "obj/", WORK + "/", MUT + "/"], check=True)
        subprocess.run(["dotnet", "restore", MUT + "/kr-test"], check=True, stdout=subprocess.DEVNULL)
    say("== which tree this log ran: the SHA-256 of each patched source file of %s, then of the cases and the project file beside this driver" % WORK)
    for rel in FILES:
        say("   %s  %s" % (sha256(WORK + "/" + rel), rel))
    for rel in ("ReaderTests.cs", "Fixture.cs", "KalaReach.Tests.csproj"):
        say("   %s  %s" % (sha256(HERE + "/" + rel), rel))
    ver = subprocess.run(["dotnet", "--version"], stdout=subprocess.PIPE, text=True).stdout.strip()
    say("== dotnet %s mutant rows; the mutant copy is built from the patched tree and the cases that stand beside the driver" % ver)
    # baseline: the unmutated tree, every named case
    cases = sorted(set(r[1] for r in ROWS))
    reset_files()
    rc, out = run_case(cases)
    base = parse(out)
    npass = sum(1 for r in base if r["status"] == "Passed"); nfail = sum(1 for r in base if r["status"] == "Failed")
    say("== BASE unmutated, named cases %s: %d passed, %d failed (results %d)" % (",".join(cases), npass, nfail, len(base)))
    ok, bad, missing = baseline_ok(cases, base)
    if not ok:
        for r in bad:
            say("   BASE NOT PASSED: %s %s %s" % (r["status"], r["fqn"], r["msg"][:100]))
        for c in missing:
            say("   BASE NO PASSED RESULT FOR CASE: %s" % c)
        say("== BASE NOT GREEN: the run stops before any row")
        sys.exit(2)
    rows = [r for r in ROWS if not want or r[0] in want]
    summary = []
    for rid, case, desc, subs in rows:
        reset_files()
        before = {}
        for f, old, new in subs:
            p = MUT + "/" + f
            if f not in before:
                before[f] = read(p)
            s = read(p)
            bom = has_bom(p)
            if s.count(old) != 1:
                say("== %s case %s: SUBSTITUTION ERROR (%d matches) in %s: %r" % (rid, case, s.count(old), f, old[:70]))
                summary.append((rid, case, "NOT-BUILT", "substitution did not match"))
                break
            write(p, s.replace(old, new), bom)
        else:
            say("== %s case %s: %s" % (rid, case, desc))
            for f in before:
                d = difflib.unified_diff(before[f].split("\n"), read(MUT + "/" + f).split("\n"), "a/" + f, "b/" + f, lineterm="", n=0)
                for l in d:
                    say("   " + l)
            rc, out = run_case([case])
            status, detail = classify(case, out)
            say("   RESULT %s: %s" % (status, detail))
            summary.append((rid, case, status, detail))
    say("== SUMMARY (%d rows)" % len(summary))
    for rid, case, status, detail in summary:
        say("   %-5s %-4s %-13s %s" % (rid, case, status, detail))
    c = {}
    d = {}
    for rid, _, s, _ in summary:
        t = d if rid in DEFENSIVE else c
        t[s] = t.get(s, 0) + 1
    say("== COUNTS (production rows) killed=%d survived=%d set-up=%d error=%d not-run=%d not-built=%d" % (
        c.get("KILLED", 0), c.get("SURVIVED", 0), c.get("SET-UP", 0), c.get("ERROR", 0), c.get("NOT-RUN", 0), c.get("NOT-BUILT", 0)))
    say("== DEFENSIVE rows (counted apart from the kills): %d, killed %d" % (sum(d.values()), d.get("KILLED", 0)))
    for rid in DEFENSIVE:
        if any(r[0] == rid for r in summary):
            say("   %s: %s" % (rid, DEFENSIVE[rid]))
    say("== THREE COUNTS killed=%d limit=0 not-built=%d (rows %d, of which defensive %d)" % (
        c.get("KILLED", 0), c.get("NOT-BUILT", 0) + d.get("NOT-BUILT", 0), len(summary), sum(d.values())))
    sv = ["%s(%s)" % (rid, s) for rid, _, s, _ in summary if s != "KILLED"]
    say("== NOT KILLED: %s" % (", ".join(sv) if sv else "none"))
    sys.exit(0 if not sv else 1)

main()
