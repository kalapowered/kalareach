// The surface of the reader patch with no behaviour, so the cases can run red.
// Every type and member that a case or the fixture uses is declared here; every body does nothing.
using System;
using System.IO;
using System.Threading;
using Microsoft.PowerShell.Internal;

namespace Microsoft.PowerShell
{
    public sealed class KalaReachChunk
    {
        public byte[] Data { get; }
        public int Count { get { return Data.Length; } }
        public long Ticks { get; }
        public Exception Error { get; }
        internal KalaReachChunk(byte[] data, long ticks, Exception error) { Data = data; Ticks = ticks; Error = error; }
    }

    public sealed class KalaReachStampedReader : IDisposable
    {
        // A reader that never ends: it gives one empty chunk with a stamp from the far future, so that a case which indexes the
        // first chunk reaches its own assertion on the chunk's content and stamp instead of an index error.
        internal bool Running { get { return true; } }
        internal bool IsBackground { get { return false; } }
        public KalaReachChunk[] Take() { return new[] { new KalaReachChunk(new byte[0], long.MaxValue, null) }; }
        public void Dispose() { }
    }

    public partial class PSConsoleReadLine
    {
        internal const int KrIdle = 0, KrAsked = 1, KrReading = 2, KrWaiting = 3, KrStopping = 4, KrDone = 5, KrClosed = 6;
        internal const int KrRearmLimit = 3;
        internal static int _krParkBoundMs = 50;
        internal int _krState, _krMapPending, _krDeferred, _krReads, _krServing, _krServeOwner, _krWakes, _krBounds, _krUntaken, _krDropped;
        internal WaitHandle _krInput;
        internal IConsole _krPlatformConsole;
        internal Func<bool> _krPeek;
        internal AutoResetEvent _krStop = new AutoResetEvent(false);
        internal AutoResetEvent _krRequest = new AutoResetEvent(false);
        internal bool _krWindows = true;
        internal Action<string> _krSeamGate;
        internal Action _krSeamBetweenReads;
        internal Action<string> _krSeamReader;
        internal bool KalaReachAsk() { return false; }
        internal bool KalaReachTakeDone() { return false; }
        internal void KalaReachWake() { }
        private void KalaReachServe(bool topLevel) { }
        internal static bool KalaReachIsReadKeyRecord(ushort eventType, int keyDown, ushort vk, ushort ch) { return false; }
        public static int KalaReachInputPending() { return 0; }
        public static bool KalaReachPark() { return false; }
        public static bool KalaReachTakeRequest(object token) { return false; }
        public static KalaReachStampedReader KalaReachAttachStream(Stream stream) { return new KalaReachStampedReader(); }
        internal static KalaReachStampedReader KalaReachAttachStream(Stream stream, int capacity) { return new KalaReachStampedReader(); }
    }
}
