using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.IO.Compression;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;

namespace DriverUpdater.App;

internal sealed class PortableInstallation
{
    private const string ExecutableName = "DriverUpdater.App.exe";
    private const string PortableMarker = "portable-release.flag";
    private const string VersionsDirectory = "versions";
    private const string ActiveMarker = "active-version.txt";
    private const string ReadyVariable = "DRIVERUPDATER_READY_EVENT";
    private const string ReadyEventPrefix = @"Local\DriverUpdater.UpdateReady.";
    private static readonly string[] RequiredFiles =
    [
        ExecutableName, "DriverUpdater.App.dll", "DriverUpdater.App.deps.json",
        "DriverUpdater.App.runtimeconfig.json", PortableMarker
    ];

    private readonly string _root;
    private readonly bool _versioned;

    private PortableInstallation(string root, Version currentVersion, bool versioned)
    {
        _root = root;
        CurrentVersion = currentVersion;
        _versioned = versioned;
    }

    public Version CurrentVersion { get; }

    public static PortableInstallation? Detect()
    {
        if (RuntimeInformation.ProcessArchitecture != Architecture.X64 ||
            Environment.ProcessPath is not { } executable ||
            !string.Equals(Path.GetFileName(executable), ExecutableName, StringComparison.OrdinalIgnoreCase) ||
            typeof(App).Assembly.GetName().Version is not { Build: >= 0, Revision: <= 0 } assemblyVersion)
            return null;

        using WindowsIdentity identity = WindowsIdentity.GetCurrent();
        if (new WindowsPrincipal(identity).IsInRole(WindowsBuiltInRole.Administrator))
            return null;

        var currentVersion = new Version(assemblyVersion.Major, assemblyVersion.Minor, assemblyVersion.Build);
        var runningDirectory = new DirectoryInfo(Path.GetDirectoryName(executable)!);
        if (!IsReleaseDirectory(runningDirectory.FullName))
            return null;

        if (runningDirectory.Parent is { } versions &&
            string.Equals(versions.Name, VersionsDirectory, StringComparison.OrdinalIgnoreCase) &&
            PortableReleaseClient.ParseVersion(runningDirectory.Name) is { } directoryVersion)
        {
            if (directoryVersion != currentVersion || !HasSafeAttributes(versions.FullName, directory: true) ||
                versions.Parent is not { } root || !IsReleaseDirectory(root.FullName))
                return null;

            return new PortableInstallation(root.FullName, currentVersion, versioned: true);
        }

        return new PortableInstallation(runningDirectory.FullName, currentVersion, versioned: false);
    }

    public async Task<bool> TryForwardAsync(string[] arguments, CancellationToken cancellationToken)
    {
        if (_versioned || ReadActiveVersion() is not { } version || version <= CurrentVersion ||
            !IsPreparedVersion(version))
            return false;

        using Process process = await LaunchVersionAsync(version, arguments, cancellationToken).ConfigureAwait(false);
        return true;
    }

    public void SignalReady()
    {
        string? id = Environment.GetEnvironmentVariable(ReadyVariable);
        Environment.SetEnvironmentVariable(ReadyVariable, null);
        if (_versioned && Guid.TryParseExact(id, "N", out _) &&
            EventWaitHandle.TryOpenExisting(ReadyEventPrefix + id, out EventWaitHandle? ready))
        {
            using (ready)
                ready.Set();
        }
    }

    public async Task ApplyAsync(PortableReleaseClient client, PortableRelease release, string[] arguments,
        CancellationToken cancellationToken)
    {
        if (release.Version <= CurrentVersion)
            throw new InvalidOperationException("A portable update must be newer than the running version.");

        string versions = Path.Combine(_root, VersionsDirectory);
        Directory.CreateDirectory(versions);
        if (!HasSafeAttributes(versions, directory: true))
            throw new IOException("The versions folder is not a regular directory.");

        string lockPath = Path.Combine(versions, ".update.lock");
        if (Path.Exists(lockPath) && !HasSafeAttributes(lockPath, directory: false))
            throw new IOException("The update lock is not a regular file.");

        using var updateLock = new FileStream(lockPath, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None);
        if (ReadActiveVersion() is { } active && active > CurrentVersion && active >= release.Version &&
            IsPreparedVersion(active))
        {
            using Process running = await LaunchVersionAsync(active, arguments, cancellationToken).ConfigureAwait(false);
            return;
        }

        string staging = Path.Combine(versions, $".staging-{Guid.NewGuid():N}");
        Directory.CreateDirectory(staging);
        try
        {
            string archive = Path.Combine(staging, "archive.zip");
            await client.DownloadAsync(release, archive, cancellationToken).ConfigureAwait(false);
            string payload = Path.Combine(staging, "payload");
            Directory.CreateDirectory(payload);
            await ExtractArchiveAsync(archive, payload, cancellationToken).ConfigureAwait(false);
            if (!IsReleaseDirectory(payload))
                throw new InvalidDataException("The archive is missing required application files.");

            string destination = VersionDirectory(release.Version);
            if (Directory.Exists(destination))
            {
                if (!await SameFilesAsync(payload, destination, cancellationToken).ConfigureAwait(false))
                    throw new IOException("The target version already exists with different files.");
            }
            else
            {
                Directory.Move(payload, destination);
            }

            using Process running = await LaunchVersionAsync(release.Version, arguments, cancellationToken)
                .ConfigureAwait(false);
            try
            {
                cancellationToken.ThrowIfCancellationRequested();
                WriteActiveVersion(release.Version);
            }
            catch
            {
                StopFailedLaunch(running);
                throw;
            }
        }
        finally
        {
            try
            {
                Directory.Delete(staging, recursive: true);
            }
            catch (Exception error) when (error is IOException or UnauthorizedAccessException)
            {
                Trace.TraceWarning(error.ToString());
            }
        }
    }

    internal static async Task ExtractArchiveAsync(string archivePath, string destination, CancellationToken token)
    {
        const long maximumExpandedSize = 512L * 1024 * 1024;
        using var archive = ZipFile.OpenRead(archivePath);
        if (archive.Entries.Count is 0 or > 2048)
            throw new InvalidDataException("The release archive has an invalid number of entries.");

        var paths = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        string destinationPrefix = Path.GetFullPath(destination) + Path.DirectorySeparatorChar;
        long totalSize = 0;
        foreach (ZipArchiveEntry entry in archive.Entries)
        {
            token.ThrowIfCancellationRequested();
            bool directory = entry.FullName.EndsWith('/');
            string relativePath = directory ? entry.FullName[..^1] : entry.FullName;
            int unixType = (entry.ExternalAttributes >> 16) & 0xF000;
            if (relativePath.Length > 240 || !relativePath.Split('/').All(IsSafeSegment) || !paths.Add(relativePath) ||
                (entry.ExternalAttributes & (int)FileAttributes.ReparsePoint) != 0 ||
                (unixType != 0 && unixType != (directory ? 0x4000 : 0x8000)))
                throw new InvalidDataException("The release archive contains an unsafe or repeated path.");

            string target = Path.GetFullPath(Path.Combine(destination, relativePath));
            if (!target.StartsWith(destinationPrefix, StringComparison.OrdinalIgnoreCase))
                throw new InvalidDataException("The release archive contains a path outside the staging directory.");

            if (directory)
            {
                if (entry.Length != 0)
                    throw new InvalidDataException("A release directory unexpectedly contains file data.");
                Directory.CreateDirectory(target);
                continue;
            }

            if (entry.Length < 0 || entry.Length > maximumExpandedSize - totalSize)
                throw new InvalidDataException("The expanded release exceeds the allowed size.");

            totalSize += entry.Length;
            Directory.CreateDirectory(Path.GetDirectoryName(target)!);
            await using Stream source = entry.Open();
            await using var output = new FileStream(target, FileMode.CreateNew, FileAccess.Write, FileShare.None,
                bufferSize: 81920, useAsync: true);
            if (await PortableReleaseClient.CopyBoundedAsync(source, output, entry.Length, token)
                .ConfigureAwait(false) != entry.Length)
                throw new InvalidDataException("A release file is truncated.");
        }
    }

    private static bool IsSafeSegment(string segment)
    {
        if (segment.Length == 0 || segment.EndsWith('.') ||
            segment.Any(character => character is not (>= '0' and <= '9' or >= 'a' and <= 'z' or >= 'A' and <= 'Z'
                or '.' or '-' or '_')))
            return false;

        string name = segment.Split('.', 2)[0].ToUpperInvariant();
        return name is not ("CON" or "PRN" or "AUX" or "NUL") &&
            !(name.Length == 4 && name[3] is >= '0' and <= '9' &&
              (name.StartsWith("COM", StringComparison.Ordinal) || name.StartsWith("LPT", StringComparison.Ordinal)));
    }

    private bool IsPreparedVersion(Version version) =>
        HasSafeAttributes(Path.Combine(_root, VersionsDirectory), directory: true) &&
        IsReleaseDirectory(VersionDirectory(version));

    private static bool IsReleaseDirectory(string directory) => HasSafeAttributes(directory, directory: true) &&
        RequiredFiles.All(file => HasSafeAttributes(Path.Combine(directory, file), directory: false));

    private static bool HasSafeAttributes(string path, bool directory)
    {
        try
        {
            FileAttributes attributes = File.GetAttributes(path);
            return (attributes & FileAttributes.ReparsePoint) == 0 &&
                ((attributes & FileAttributes.Directory) != 0) == directory;
        }
        catch (Exception error) when (error is FileNotFoundException or DirectoryNotFoundException)
        {
            return false;
        }
    }

    private string VersionDirectory(Version version) => Path.Combine(_root, VersionsDirectory, version.ToString(3));

    private Version? ReadActiveVersion()
    {
        string path = Path.Combine(_root, ActiveMarker);
        if (!HasSafeAttributes(path, directory: false))
            return null;

        using var marker = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read | FileShare.Delete);
        if (marker.Length > 32)
            return null;

        byte[] bytes = new byte[marker.Length];
        marker.ReadExactly(bytes);
        return PortableReleaseClient.ParseVersion(Encoding.ASCII.GetString(bytes));
    }

    private void WriteActiveVersion(Version version)
    {
        string replacement = Path.Combine(_root, $".active-version-{Guid.NewGuid():N}.tmp");
        bool created = false;
        try
        {
            using (var marker = new FileStream(replacement, FileMode.CreateNew, FileAccess.Write, FileShare.None))
            {
                created = true;
                marker.Write(Encoding.ASCII.GetBytes(version.ToString(3)));
                marker.Flush(flushToDisk: true);
            }

            File.Move(replacement, Path.Combine(_root, ActiveMarker), overwrite: true);
            created = false;
        }
        finally
        {
            if (created)
                File.Delete(replacement);
        }
    }

    private async Task<Process> LaunchVersionAsync(Version version, string[] arguments, CancellationToken token)
    {
        if (!IsPreparedVersion(version))
            throw new IOException("The prepared release is incomplete.");

        string directory = VersionDirectory(version);
        string id = Guid.NewGuid().ToString("N");
        using var ready = new EventWaitHandle(false, EventResetMode.ManualReset, ReadyEventPrefix + id);
        var start = new ProcessStartInfo(Path.Combine(directory, ExecutableName))
        {
            UseShellExecute = false,
            WorkingDirectory = directory
        };
        foreach (string argument in arguments)
            start.ArgumentList.Add(argument);

        start.Environment[ReadyVariable] = id;
        Process process = Process.Start(start) ?? throw new IOException("The prepared release could not be started.");
        try
        {
            var timer = Stopwatch.StartNew();
            while (timer.Elapsed < TimeSpan.FromSeconds(20) && !process.HasExited)
            {
                token.ThrowIfCancellationRequested();
                if (ready.WaitOne(0))
                    return process;
                await Task.Delay(100, token).ConfigureAwait(false);
            }

            throw new IOException("The prepared release did not finish starting.");
        }
        catch
        {
            StopFailedLaunch(process);
            process.Dispose();
            throw;
        }
    }

    private static void StopFailedLaunch(Process process)
    {
        try
        {
            if (!process.HasExited)
                process.Kill();
        }
        catch (Exception error) when (error is Win32Exception or InvalidOperationException)
        {
            Trace.TraceWarning(error.ToString());
        }
    }

    private static async Task<bool> SameFilesAsync(string expected, string existing, CancellationToken token)
    {
        if (!HasSafeAttributes(existing, directory: true))
            return false;

        var original = new DirectoryInfo(expected);
        var candidate = new DirectoryInfo(existing);
        return await CompareDirectoriesAsync(original, candidate, token).ConfigureAwait(false);
    }

    private static async Task<bool> CompareDirectoriesAsync(DirectoryInfo expected, DirectoryInfo existing,
        CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        FileSystemInfo[] expectedEntries = expected.GetFileSystemInfos();
        var existingEntries = existing.GetFileSystemInfos().ToDictionary(entry => entry.Name, StringComparer.OrdinalIgnoreCase);
        if (expectedEntries.Length != existingEntries.Count)
            return false;

        foreach (FileSystemInfo entry in expectedEntries)
        {
            token.ThrowIfCancellationRequested();
            if (!existingEntries.TryGetValue(entry.Name, out FileSystemInfo? other) ||
                (other.Attributes & FileAttributes.ReparsePoint) != 0)
                return false;

            if (entry is DirectoryInfo expectedDirectory && other is DirectoryInfo existingDirectory)
            {
                if (!await CompareDirectoriesAsync(expectedDirectory, existingDirectory, token).ConfigureAwait(false))
                    return false;
            }
            else if (entry is not FileInfo expectedFile || other is not FileInfo existingFile ||
                     !await CompareFilesAsync(expectedFile, existingFile, token).ConfigureAwait(false))
            {
                return false;
            }
        }

        return true;
    }

    private static async Task<bool> CompareFilesAsync(FileInfo expected, FileInfo existing, CancellationToken token)
    {
        if (expected.Length != existing.Length)
            return false;

        using FileStream first = expected.OpenRead();
        using FileStream second = existing.OpenRead();
        byte[] firstHash = await SHA256.HashDataAsync(first, token).ConfigureAwait(false);
        byte[] secondHash = await SHA256.HashDataAsync(second, token).ConfigureAwait(false);
        return firstHash.AsSpan().SequenceEqual(secondHash);
    }
}
