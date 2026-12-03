// Fixture for the reader state machine cases: a mock console that models
// the console's input buffer, one machine per case (the singleton is reset, its key thread restarted), a reader
// thread, and a hook the engine events call.
using System;
using System.Collections.Generic;
using System.Linq;
using System.Management.Automation;
using System.Management.Automation.Runspaces;
using System.Reflection;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.PowerShell;
using Microsoft.PowerShell.Internal;
using Microsoft.PowerShell.PSReadLine;
using Xunit;

namespace KalaReach.Tests
{
    // Public so that the engine event actions (script blocks) can call it.
    public static class Hook
    {
        public static Action OnRequest;
        public static Action OnIdle;
        public static int Requests;
        public static int Idles;
        public static volatile string Error;
        public static int Lates, Backlogs;
        public static Action OnBacklog;
        public static Action<object> OnSeen;
        public static void Seen(object token) { OnSeen?.Invoke(token); }
        // The request action takes the serve's token first: Request counts the actions that ran inside their serve, Late the ones that found a dead token.
        public static void Request() { Interlocked.Increment(ref Requests); OnRequest?.Invoke(); }
        public static void Late() { Interlocked.Increment(ref Lates); }
        public static void Backlog() { Interlocked.Increment(ref Backlogs); OnBacklog?.Invoke(); }
        public static void Idle() { Interlocked.Increment(ref Idles); OnIdle?.Invoke(); }
    }

    // A record in the mock console's input buffer, as the console's own fields: event type (1 key, 0x10 focus),
    // key-down flag, virtual key and character. Key: a record that every supported runtime returns from ReadKey.
    internal sealed class Rec
    {
        public char Ch; public int Repeat = 1;
        public ushort Type = 1; public int Down = 1; public ushort Vk = 0x41;
        private static bool Modifier(ushort vk) { return (vk >= 0x10 && vk <= 0x12) || vk == 0x14 || vk == 0x90 || vk == 0x91; }
        public bool Key { get { return Type == 1 && Down != 0 && !Modifier(Vk); } }
        public bool AltUpChar { get { return Type == 1 && Down == 0 && Vk == 0x12 && Ch != 0; } }
        public bool ModDownChar { get { return Type == 1 && Down != 0 && Modifier(Vk) && Ch != 0; } }       // a modifier key-down that carries a character
        public static Rec K(char c) { return new Rec { Ch = c }; }
        public static Rec NoKey() { return new Rec { Type = 0x10, Down = 0, Vk = 0 }; }               // a focus record
        public static Rec KeyUp() { return new Rec { Down = 0 }; }                                      // a key-up alone
        public static Rec Mod() { return new Rec { Vk = 0x10 }; }                                       // Shift down
        public static Rec AltUp(char c) { return new Rec { Ch = c, Down = 0, Vk = 0x12 }; }             // the end of an Alt+numpad entry
        public static Rec ModChar(char c) { return new Rec { Ch = c, Vk = 0x11 }; }                     // a Control key-down that carries a character
    }

    // A map that holds an escape for 700 ms and then gives it alone, or with the next key at once: the escape-sequence branch of the key thread.
    internal sealed class EscapeMap : ICharMap
    {
        private readonly Queue<ConsoleKeyInfo> _out = new Queue<ConsoleKeyInfo>();
        private ConsoleKeyInfo? _held; private readonly System.Diagnostics.Stopwatch _since = new System.Diagnostics.Stopwatch();
        public long EscapeTimeout { get; set; }
        private bool TimedOut { get { return _held.HasValue && _since.ElapsedMilliseconds >= 700; } }
        public bool InEscapeSequence { get { return _held.HasValue && !TimedOut; } }
        public bool HoldsInput { get { return _held.HasValue || _out.Count > 0; } }
        public bool KeyAvailable { get { return _out.Count > 0 || TimedOut; } }
        public void ProcessKey(ConsoleKeyInfo key)
        {
            if (_held.HasValue) { _out.Enqueue(_held.Value); _held = null; _out.Enqueue(key); }
            else if (key.KeyChar == '\x1b') { _held = key; _since.Restart(); }
            else _out.Enqueue(key);
        }
        public ConsoleKeyInfo ReadKey()
        {
            if (_out.Count == 0 && TimedOut) { var k = _held.Value; _held = null; return k; }
            return _out.Dequeue();
        }
    }

    internal sealed class MockConsole : IConsole
    {
        private readonly object _lock = new object();
        private readonly List<Rec> _buf = new List<Rec>();
        private int _cache; private Rec _cacheRec;
        public readonly ManualResetEvent Handle = new ManualResetEvent(false);
        public int KeyAvailableCalls, ReadKeyCalls;
        public volatile ManualResetEventSlim ReadGate;   // ReadKey blocks here after it took its record
        public volatile ManualResetEventSlim AvailGate;  // KeyAvailable blocks here when called
        public Func<char, int> ReadDelayMs;
        // .NET 8 (PowerShell 7.4): KeyAvailable drops an Alt key-up that carries a character, ReadKey returns it; ReadKey also returns a
        // modifier key-down that carries a character, which KeyAvailable drops.
        // .NET 9 and later use one predicate for both.
        public bool Runtime8;
        private bool ReadOk(Rec r) { return r.Key || r.AltUpChar || (Runtime8 && r.ModDownChar); }
        private bool AvailOk(Rec r) { return r.Key || (r.AltUpChar && !Runtime8); }
        private volatile bool _dead;
        // End a ReadKey that waits for a record (the case is over): it returns a dummy key.
        public void Kill() { _dead = true; ReadGate?.Set(); AvailGate?.Set(); }

        private void Sync() { if (_buf.Count == 0) Handle.Reset(); else Handle.Set(); }
        public void Push(params Rec[] r) { lock (_lock) { _buf.AddRange(r); Sync(); } }
        public int Count { get { lock (_lock) return _buf.Count; } }
        // The console's peek, with the production filter.
        public bool Peek() { lock (_lock) return _buf.Any(r => PSConsoleReadLine.KalaReachIsReadKeyRecord(r.Type, r.Down, r.Vk, r.Ch)); }

        public bool KeyAvailable
        {
            get
            {
                Interlocked.Increment(ref KeyAvailableCalls);
                var g = AvailGate; if (g != null) g.Wait();
                lock (_lock)
                {
                    if (_cache > 0) return true;
                    while (_buf.Count > 0 && !AvailOk(_buf[0])) _buf.RemoveAt(0);
                    Sync();
                    return _buf.Count > 0;
                }
            }
        }

        public ConsoleKeyInfo ReadKey()
        {
            Interlocked.Increment(ref ReadKeyCalls);
            Rec r = null;
            while (r == null)
            {
                lock (_lock)
                {
                    if (_cache > 0) { _cache--; r = _cacheRec; }
                    else
                    {
                        while (_buf.Count > 0 && r == null)
                        {
                            var h = _buf[0]; _buf.RemoveAt(0);
                            if (!ReadOk(h)) continue;
                            r = h;
                            if (h.Repeat > 1) { _cache = h.Repeat - 1; _cacheRec = h; }
                        }
                        Sync();
                    }
                }
                if (r == null && _dead) return new ConsoleKeyInfo('\x03', ConsoleKey.C, false, false, true);
                if (r == null) Handle.WaitOne(20);
            }
            int d = ReadDelayMs?.Invoke(r.Ch) ?? 0; if (d > 0) Thread.Sleep(d);
            var gate = ReadGate; if (gate != null) gate.Wait();
            var key = r.Ch == '\x1b' ? ConsoleKey.Escape : (ConsoleKey)char.ToUpperInvariant(r.Ch);
            return new ConsoleKeyInfo(r.Ch, key, false, false, false);
        }

        public int CursorLeft { get; set; } public int CursorTop { get; set; } public int CursorSize { get; set; }
        public bool CursorVisible { get; set; } public int BufferWidth { get; set; } = 80; public int BufferHeight { get; set; } = 25;
        public int WindowWidth { get; set; } = 80; public int WindowHeight { get; set; } = 25; public int WindowTop { get; set; }
        public ConsoleColor BackgroundColor { get; set; } public ConsoleColor ForegroundColor { get; set; }
        public Encoding OutputEncoding { get; set; } = Encoding.UTF8;
        public void SetWindowPosition(int left, int top) { } public void SetCursorPosition(int left, int top) { }
        public void WriteLine(string s) { } public void Write(string s) { } public void BlankRestOfLine() { }
    }

    internal static class Env
    {
        private static Runspace _rs;
        private static EngineIntrinsics _ei;
        private static readonly BindingFlags NP = BindingFlags.Instance | BindingFlags.NonPublic | BindingFlags.Public;
        public static Runspace Rs { get { return _rs; } }

        public static void Ensure()
        {
            if (_rs == null)
            {
                _rs = RunspaceFactory.CreateRunspace(InitialSessionState.CreateDefault2());
                _rs.Open();
                _ei = (EngineIntrinsics)_rs.SessionStateProxy.GetVariable("ExecutionContext");
            }
            Runspace.DefaultRunspace = _rs;
        }

        public static EngineIntrinsics Ei { get { return _ei; } }
        public static T Get<T>(object o, string f) { return (T)typeof(PSConsoleReadLine).GetField(f, NP).GetValue(o); }
        public static void Set(object o, string f, object v) { typeof(PSConsoleReadLine).GetField(f, NP).SetValue(o, v); }
        public static void RegisterRequest(bool nested = false, string action = "if ([Microsoft.PowerShell.PSConsoleReadLine]::KalaReachTakeRequest($Event.SourceArgs[0])) { [KalaReach.Tests.Hook]::Request() } else { [KalaReach.Tests.Hook]::Late() }")
        {
            Script("Register-EngineEvent -SourceIdentifier KalaReach.ReaderRequest -SupportEvent -Action { " + action + " }", nested);
        }
        public static void Script(string text, bool nested = false)
        {
            using (var ps = nested ? PowerShell.Create(RunspaceMode.CurrentRunspace) : PowerShell.Create(_rs)) { ps.AddScript(text).Invoke(); }
        }
    }

    // One machine per case: the singleton with its key thread restarted on a fresh mock console.
    internal sealed class Machine : IDisposable
    {
        public readonly PSConsoleReadLine S;
        public readonly MockConsole C = new MockConsole();
        private Thread _thread;
        private static bool _inited;
        // The case's own hook on the reader's seam points ("head", "claimed", "dispatched", "bound").
        public Action<string> OnSeam;
        public volatile int ReaderThreadId;
        public volatile bool HintedIdleAtHead;   // a case whose order lets the head find the word Idle with the thread's hint pending
        public System.Collections.Generic.IEnumerable<string> Violations { get { return _violations; } }   // waits entered in a state that nobody will wake from
        private readonly System.Collections.Concurrent.ConcurrentBag<string> _violations = new System.Collections.Concurrent.ConcurrentBag<string>();
        private readonly System.Collections.Concurrent.ConcurrentBag<Thread> _readers = new System.Collections.Concurrent.ConcurrentBag<Thread>();
        // The state the reader's context gives the park: how many reads are active and whether a request is being served.
        // The calling thread is the thread that serves: the guard and the park answer to no other thread while a serve runs.
        public void Ctx(int reads = 1, int serving = 1) { S._krReads = reads; S._krServing = serving; S._krServeOwner = Thread.CurrentThread.ManagedThreadId; }

        // Run f on a thread of its own that serves the request for the call (the park waits for the key thread, so a case that acts
        // on the key thread meanwhile cannot call it on its own thread). The thread is the serve's owner; its id replaces the case's.
        public Task<T> AsReader<T>(Func<T> f)
        {
            var tcs = new TaskCompletionSource<T>();
            var t = new Thread(() =>
            {
                S._krServeOwner = Thread.CurrentThread.ManagedThreadId;
                try { tcs.TrySetResult(f()); } catch (Exception e) { tcs.TrySetException(e); }
            }) { IsBackground = true, Name = "test serve" };
            _readers.Add(t);
            t.Start();
            return tcs.Task;
        }
        private static MockConsole _previous;

        public Machine(ICharMap map = null, bool engine = false)
        {
            Env.Ensure();
            var f = typeof(PSConsoleReadLine).GetField("_singleton", BindingFlags.Static | BindingFlags.NonPublic);
            S = (PSConsoleReadLine)f.GetValue(null);
            var init = typeof(PSConsoleReadLine).GetMethod("Initialize", BindingFlags.Instance | BindingFlags.NonPublic);
            if (!_inited) { init.Invoke(S, new object[] { Env.Rs, Env.Ei }); _inited = true; }
            Stop();
            _previous = C;
            Env.Get<ManualResetEvent>(S, "_closingWaitHandle").Reset();
            Env.Get<AutoResetEvent>(S, "_readKeyWaitHandle").Reset();
            Env.Get<AutoResetEvent>(S, "_keyReadWaitHandle").Reset();
            S._krStop.Reset(); S._krRequest.Reset();
            S._krState = PSConsoleReadLine.KrIdle; S._krMapPending = 0; S._krDeferred = 0; S._krReads = 0; S._krServing = 0; S._krServeOwner = 0; S._krWakes = 0; S._krBounds = 0;
            S._krSeamGate = null; S._krSeamBetweenReads = null; S._krWindows = true;
            // The reader seam: the invariant of every wait (the state is neither Idle nor Closed when the reader is about to wait),
            // then the case's own hook.
            S._krSeamReader = n =>
            {
                if (n == "head")
                {
                    ReaderThreadId = Thread.CurrentThread.ManagedThreadId;
                    int st = Volatile.Read(ref S._krState);
                    if (st == PSConsoleReadLine.KrIdle || st == PSConsoleReadLine.KrClosed)
                    {
                        // Idle at the head is an error (the head asks, so the word is Asked or later) unless the case says that its order lets the
                        // head's Ask fail in Stopping and the thread go Stopping to Idle before this read: then the thread's hint (the reader's
                        // request event) must be pending, and it is put back.
                        if (st == PSConsoleReadLine.KrIdle && HintedIdleAtHead && S._krRequest.WaitOne(100)) S._krRequest.Set();
                        else _violations.Add("wait entered in state " + st);
                    }
                }
                OnSeam?.Invoke(n);
            };
            Q.Clear();
            Env.Set(S, "_console", C);
            Env.Set(S, "_charMap", map ?? new DotNetCharMap());
            Env.Set(S, "_engineIntrinsics", engine ? Env.Ei : null);
            Env.Set(S, "_inputAccepted", false);
            Env.Set(S, "_cancelReadCancellationToken", default(System.Threading.CancellationToken));
            Env.Set(S, "_lineAcceptedExceptionThrown", false);
            S._krInput = C.Handle; S._krPeek = C.Peek; S._krPlatformConsole = C;
            Env.Script("Get-EventSubscriber -Force | Unregister-Event -Force");
            if (engine)
            {
                Env.RegisterRequest();
                Env.Script("Register-EngineEvent -SourceIdentifier PowerShell.OnIdle -SupportEvent -Action { [KalaReach.Tests.Hook]::Idle() }");
            }
            S._krUntaken = 0; S._krDropped = 0;
            Hook.OnRequest = null; Hook.OnIdle = null; Hook.OnBacklog = null; Hook.OnSeen = null; Hook.Requests = 0; Hook.Idles = 0; Hook.Lates = 0; Hook.Backlogs = 0; Hook.Error = null;
            var proc = (Action)Delegate.CreateDelegate(typeof(Action), S, typeof(PSConsoleReadLine).GetMethod("ReadKeyThreadProc", NP_M));
            _thread = new Thread(() => proc()) { IsBackground = true, Name = "test key thread" };
            Env.Set(S, "_readKeyThread", _thread);
            _thread.Start();
        }
        private static readonly BindingFlags NP_M = BindingFlags.Instance | BindingFlags.NonPublic;

        private void Stop()
        {
            var old = Env.Get<Thread>(S, "_readKeyThread");
            Env.Get<ManualResetEvent>(S, "_closingWaitHandle").Set();
            _previous?.Kill();
            if (old != null && !old.Join(3000)) throw new Exception("the previous key thread did not end");
        }

        // A gate that a case holds a thread at; Dispose opens every gate, so a failed case leaves no thread held.
        private readonly System.Collections.Concurrent.ConcurrentBag<ManualResetEventSlim> _gates = new System.Collections.Concurrent.ConcurrentBag<ManualResetEventSlim>();
        private PoolStarved _starved;
        public void Starve() { _starved = new PoolStarved(); }
        public ManualResetEventSlim Gate() { var e = new ManualResetEventSlim(false); _gates.Add(e); return e; }

        private bool _finished;
        private System.Collections.Generic.List<string> _problems = new System.Collections.Generic.List<string>();

        // End the case: open every gate, release the pool, close the console and join every thread the case made.
        // Returns what is wrong (a thread that did not end, a wait entered in a state nobody wakes from); a case ends with
        // Assert.Empty(m.Finish()), so the check is an assertion of the case body.
        public System.Collections.Generic.IReadOnlyList<string> Finish()
        {
            if (_finished) return _problems;
            _finished = true;
            foreach (var g in _gates) g.Set();
            _starved?.Release();
            C.Kill();
            Env.Get<ManualResetEvent>(S, "_closingWaitHandle").Set();
            if (!_thread.Join(3000)) _problems.Add("the key thread did not end");
            foreach (var r in _readers) { if (!r.Join(3000)) _problems.Add("a reader did not end: " + r.Name); }
            foreach (var v in _violations) _problems.Add(v);
            Hook.OnRequest = null; Hook.OnIdle = null; Hook.OnBacklog = null; Hook.OnSeen = null;
            S._krSeamReader = null;
            return _problems;
        }

        public void Dispose() { Finish(); }

        public Queue<PSKeyInfo> Q { get { return Env.Get<Queue<PSKeyInfo>>(S, "_queuedKeys"); } }
        public int State { get { return Volatile.Read(ref S._krState); } }
        public bool ThreadEnded { get { return !_thread.IsAlive; } }
        public bool KeyReadSignalled { get { return Env.Get<AutoResetEvent>(S, "_keyReadWaitHandle").WaitOne(0); } }

        public void WaitState(int state, int ms = 3000)
        {
            Assert.True(Wait.Until(() => State == state, ms), "state " + State + ", wanted " + state);
        }
        public void WaitThreadAt(string gate, int ms = 3000)
        {
            Assert.True(Wait.Until(() => _at == gate, ms), "the thread did not reach gate " + gate);
        }
        private volatile string _at;
        public string At { get { return _at; } }
        // Hold the thread at a named gate until Release is called.
        public ManualResetEventSlim Hold(string gate)
        {
            var ev = Gate();
            S._krSeamGate = g => { if (g == gate) { _at = g; ev.Wait(); _at = null; } };
            return ev;
        }

        // One ReadKey call on a thread of its own. With the engine on, it runs inside a running pipeline, as
        // PSConsoleHostReadLine does, so the tick's nested pipeline is legal. A nested read passes pipeline: false.
        // The task completes after the pipeline has ended: a following read starts its own pipeline at once, and the
        // runspace refuses a second one while the first has not yet ended.
        public Task<PSKeyInfo> Read(bool top = true, bool pipeline = true)
        {
            var tcs = new TaskCompletionSource<PSKeyInfo>();
            bool engine = pipeline && Env.Get<EngineIntrinsics>(S, "_engineIntrinsics") != null;
            PSKeyInfo result = default(PSKeyInfo);
            Exception fault = null;
            Func<object> work = () =>
            {
                try { result = PSConsoleReadLine.ReadKey(top); }
                catch (Exception e) { fault = e; }
                return null;
            };
            var t = new Thread(() =>
            {
                try
                {
                    if (engine)
                    {
                        int id = Runner.Add(work);
                        using (var ps = PowerShell.Create(Env.Rs)) { ps.AddScript("[KalaReach.Tests.Runner]::Run(" + id + ")").Invoke(); }
                    }
                    else { work(); }
                }
                catch (Exception e) { fault = fault ?? e; }
                if (fault != null) tcs.TrySetException(fault); else tcs.TrySetResult(result);
            }) { IsBackground = true, Name = "test reader" };
            _readers.Add(t);
            t.Start();
            return tcs.Task;
        }
    }

    // Public so that a script can call it: runs a piece of work inside a running pipeline.
    public static class Runner
    {
        private static readonly System.Collections.Concurrent.ConcurrentDictionary<int, Func<object>> Work = new System.Collections.Concurrent.ConcurrentDictionary<int, Func<object>>();
        private static int _next;
        internal static int Add(Func<object> f) { int id = Interlocked.Increment(ref _next); Work[id] = f; return id; }
        public static object Run(int id) { Func<object> f; Work.TryRemove(id, out f); return f(); }
    }

    // Occupy every pool thread that can start at once, and queue more blocked items behind them, so that nothing
    // queued to the pool can run until Release.
    internal sealed class PoolStarved
    {
        private readonly ManualResetEventSlim _release = new ManualResetEventSlim(false);
        public PoolStarved()
        {
            ThreadPool.GetMinThreads(out int workers, out int _);
            int started = 0;
            for (int i = 0; i < workers + 8; i++) ThreadPool.QueueUserWorkItem(_ => { Interlocked.Increment(ref started); _release.Wait(); });
            Assert.True(Wait.Until(() => Volatile.Read(ref started) >= workers, 3000), "the pool did not fill");
        }
        public void Release() { _release.Set(); }
    }

    internal static class Wait
    {
        public static bool Until(Func<bool> c, int ms = 3000)
        {
            var end = DateTime.UtcNow.AddMilliseconds(ms);
            while (DateTime.UtcNow < end) { if (c()) return true; Thread.Sleep(2); }
            return c();
        }
        public static bool Holds(Func<bool> c, int ms)
        {
            var end = DateTime.UtcNow.AddMilliseconds(ms);
            while (DateTime.UtcNow < end) { if (!c()) return false; Thread.Sleep(2); }
            return true;
        }
    }
}
