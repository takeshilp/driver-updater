using System.Diagnostics;
using System.Runtime.InteropServices;
using DriverUpdater.Inventory;
using Microsoft.CSharp.RuntimeBinder;

namespace DriverUpdater.Updates;

public sealed record WindowsUpdateResult(IReadOnlyList<DriverCandidate> Candidates, bool IsPartial);

public sealed class WindowsUpdateSearch
{
    private const string Criteria = "IsInstalled=0 and IsHidden=0 and Type='Driver'";
    private static readonly TimeSpan SearchTimeout = TimeSpan.FromMinutes(3);

    private static readonly SemaphoreSlim SearchGate = new(1);

    public async Task<WindowsUpdateResult> SearchAsync(
        InventorySnapshot snapshot, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(snapshot);
        await SearchGate.WaitAsync(cancellationToken).ConfigureAwait(false);
        try
        {
            return await Task.Run(() => Search(snapshot, cancellationToken), cancellationToken).ConfigureAwait(false);
        }
        finally
        {
            SearchGate.Release();
        }
    }

    private static WindowsUpdateResult Search(InventorySnapshot snapshot, CancellationToken cancellationToken)
    {
        cancellationToken.ThrowIfCancellationRequested();
        var sessionType = Type.GetTypeFromProgID("Microsoft.Update.Session", throwOnError: true)!;
        dynamic session = Activator.CreateInstance(sessionType)!;
        try
        {
            session.ClientApplicationID = "DriverUpdater";
            dynamic searcher = session.CreateUpdateSearcher();
            try
            {
                // Retain the configured service and policies, and prohibit WUA client upgrades.
                searcher.CanAutomaticallyUpgradeService = false;
                var completion = new SearchCompletionCallback();
                dynamic job = searcher.BeginSearch(Criteria, completion, null);
                try
                {
                    WaitForSearch(job, cancellationToken);
                    dynamic result = searcher.EndSearch(job);
                    try
                    {
                        return ReadResult(result, snapshot, cancellationToken);
                    }
                    finally
                    {
                        Release(result);
                    }
                }
                finally
                {
                    try { job.CleanUp(); }
                    finally { Release(job); }
                }
            }
            finally
            {
                Release(searcher);
            }
        }
        finally
        {
            Release(session);
        }
    }

    private static void WaitForSearch(dynamic job, CancellationToken cancellationToken)
    {
        var timer = Stopwatch.StartNew();
        while (!(bool)job.IsCompleted)
        {
            if (cancellationToken.IsCancellationRequested || timer.Elapsed >= SearchTimeout)
            {
                job.RequestAbort();
                cancellationToken.ThrowIfCancellationRequested();
                throw new TimeoutException("Windows Update search timed out.");
            }

            Thread.Sleep(150);
        }

        cancellationToken.ThrowIfCancellationRequested();
    }

    private static WindowsUpdateResult ReadResult(
        dynamic result, InventorySnapshot snapshot, CancellationToken cancellationToken)
    {
        const int succeeded = 2;
        const int succeededWithErrors = 3;
        int resultCode = result.ResultCode;
        if (resultCode is not (succeeded or succeededWithErrors))
            throw new InvalidOperationException($"Windows Update search result: {resultCode}.");

        bool partial = resultCode == succeededWithErrors;
        var candidates = new List<DriverCandidate>();
        dynamic updates = result.Updates;
        try
        {
            int count = updates.Count;
            for (var index = 0; index < count; index++)
            {
                cancellationToken.ThrowIfCancellationRequested();
                dynamic update = updates.Item(index);
                try
                {
                    DriverCandidate? candidate = ReadUpdate(update, snapshot);
                    if (candidate is not null)
                        candidates.Add(candidate);
                }
                catch (Exception ex) when (ex is COMException or RuntimeBinderException)
                {
                    partial = true;
                }
                finally
                {
                    Release(update);
                }
            }
        }
        finally
        {
            Release(updates);
        }

        return new WindowsUpdateResult(candidates.AsReadOnly(), partial);
    }

    private static DriverCandidate? ReadUpdate(dynamic update, InventorySnapshot snapshot)
    {
        string title = update.Title;
        string? hardwareId = ReadOptional<string>(() => update.DriverHardwareID);
        string? driverClass = ReadOptional<string>(() => update.DriverClass);
        if (DriverMatching.IsFirmware(driverClass, hardwareId))
            return null;

        string? provider = ReadOptional<string>(() => update.DriverProvider);
        var date = ReadOptional<DateTime?>(() => update.DriverVerDate);
        // WUA provides a date here. The version must come from inspecting the actual INF.
        var optional = ReadOptional<bool?>(() => update.BrowseOnly);

        var matches = new Dictionary<string, DriverCandidateMatch>(StringComparer.OrdinalIgnoreCase);
        AddMatches(hardwareId, snapshot, matches);

        object? entriesObject = ReadOptional<object>(() => update.WindowsDriverUpdateEntries);
        if (entriesObject is not null)
        {
            dynamic entries = entriesObject;
            try
            {
                int count = entries.Count;
                for (int index = 0; index < count; index++)
                {
                    dynamic entry = entries.Item(index);
                    try
                    {
                        string? entryId = ReadOptional<string>(() => entry.DriverHardwareID);
                        string? entryClass = ReadOptional<string>(() => entry.DriverClass);
                        if (DriverMatching.IsFirmware(entryClass, entryId))
                            return null;

                        AddMatches(entryId, snapshot, matches);
                    }
                    finally
                    {
                        Release(entry);
                    }
                }
            }
            finally
            {
                Release(entriesObject);
            }
        }

        return new DriverCandidate(DriverCandidateSource.WindowsUpdate, title, provider, null,
            date is { Year: >= 1900 } ? date : null, driverClass, optional, matches.Values.ToArray());
    }

    private static void AddMatches(string? hardwareId, InventorySnapshot snapshot,
        Dictionary<string, DriverCandidateMatch> matches)
    {
        if (string.IsNullOrWhiteSpace(hardwareId))
            return;

        foreach (var device in snapshot.Devices)
        {
            if (DriverMatching.Find(device, hardwareId, []) is not { } match)
                continue;

            if (!matches.TryGetValue(match.InstanceId, out var current) || match.Kind < current.Kind)
                matches[match.InstanceId] = match;
        }
    }

    private static T? ReadOptional<T>(Func<T> read)
    {
        try { return read(); }
        catch (RuntimeBinderException) { return default; }
        catch (COMException ex) when (ex.HResult is unchecked((int)0x80020003)
            or unchecked((int)0x80020006) or unchecked((int)0x80004001))
        {
            return default;
        }
    }

    private static void Release(object value) => Marshal.ReleaseComObject(value);
}

[ComVisible(true)]
[Guid("88aee058-d4b0-4725-a2f1-814a67ae964c")]
[InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface ISearchCompletedCallback
{
    [PreserveSig]
    int Invoke(nint searchJob, nint callbackArgs);
}

[ComVisible(true)]
[ClassInterface(ClassInterfaceType.None)]
[ComDefaultInterface(typeof(ISearchCompletedCallback))]
public sealed class SearchCompletionCallback : ISearchCompletedCallback
{
    public int Invoke(nint searchJob, nint callbackArgs) => 0;
}
