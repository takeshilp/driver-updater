using System.ComponentModel;
using System.Security.Cryptography;
using DriverUpdater.Inventory;
using DriverUpdater.Updates;

namespace DriverUpdater.Packages;

public sealed class PackagePreparation
{
    private const long MaxInputBytes = 512L * 1024 * 1024;
    private const long MaxInfBytes = 8L * 1024 * 1024;
    private const long MaxRawPackageBytes = 1024L * 1024 * 1024;
    private static readonly string[] Extensions = [".inf", ".zip", ".cab"];

    public Task<PackageInspectionResult> InspectLocalAsync(
        string inputPath, string workDirectory, InventorySnapshot snapshot, IProgress<PackageProgress>? progress = null,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(snapshot);
        return Task.Run(() => Inspect(inputPath, workDirectory, snapshot, progress, cancellationToken), cancellationToken);
    }

    public async Task<PackageInspectionResult> DownloadAndInspectAsync(
        Uri uri, string workDirectory, InventorySnapshot snapshot, IProgress<PackageProgress>? progress = null,
        CancellationToken cancellationToken = default)
    {
        var downloads = Path.Combine(Path.GetFullPath(workDirectory), "downloads");
        var downloaded = await new PackageDownloader().DownloadAsync(uri, downloads, progress, cancellationToken)
            .ConfigureAwait(false);
        try
        {
            var result = await InspectLocalAsync(downloaded, workDirectory, snapshot, progress, cancellationToken)
                .ConfigureAwait(false);
            string name = Path.GetFileName(uri.AbsolutePath);
            return result with { Name = string.IsNullOrEmpty(name) ? result.Name : name };
        }
        finally
        {
            File.Delete(downloaded);
        }
    }

    private static PackageInspectionResult Inspect(string inputPath, string workDirectory, InventorySnapshot snapshot,
        IProgress<PackageProgress>? progress, CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        string source = Path.GetFullPath(inputPath);
        string extension = Path.GetExtension(source).ToLowerInvariant();
        if (!Extensions.Contains(extension))
            throw new ArgumentException("Select an INF, ZIP or CAB file.", nameof(inputPath));
        string name = DriverPackagePaths.FileName(Path.GetFileName(source));
        string sourceRoot = Path.GetDirectoryName(source)!;
        source = DriverPackagePaths.Resolve(sourceRoot, name);
        var root = Directory.CreateDirectory(Path.GetFullPath(workDirectory)).FullName;
        if ((File.GetAttributes(root) & FileAttributes.ReparsePoint) != 0)
            throw new InvalidDataException("The package work directory must not be a reparse point.");

        string temp = Path.Combine(root, "inspect-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(temp);
        try
        {
            string content = Directory.CreateDirectory(Path.Combine(temp, "files")).FullName;
            bool rawInf = extension == ".inf";
            progress?.Report(new PackageProgress(PackageProgressStage.Extracting, 0, null));
            string copiedSource = Path.Combine(rawInf ? content : temp, name);
            string digest = SnapshotFile(source, copiedSource, rawInf ? MaxInfBytes : MaxInputBytes, token);
            if (!rawInf)
                PackageArchive.Extract(copiedSource, content, progress, token);

            string[] infs = rawInf ? [copiedSource] : Directory.EnumerateFiles(content, "*.*", SearchOption.AllDirectories)
                .Where(path => string.Equals(Path.GetExtension(path), ".inf", StringComparison.OrdinalIgnoreCase))
                .Order(StringComparer.OrdinalIgnoreCase).Take(129).ToArray();
            if (infs.Length is 0 or > 128)
                throw new InvalidDataException("The package must contain between one and 128 INF files.");

            var reports = new List<PackageDriverInspection>(infs.Length);
            progress?.Report(new PackageProgress(PackageProgressStage.Checking, 0, infs.Length));
            foreach (string infPath in infs)
            {
                token.ThrowIfCancellationRequested();
                reports.Add(InspectInf(infPath, content, rawInf ? sourceRoot : null, snapshot, token));
                progress?.Report(new PackageProgress(PackageProgressStage.Checking, reports.Count, infs.Length));
            }

            return new PackageInspectionResult(name, digest, reports.AsReadOnly());
        }
        finally
        {
            try { Directory.Delete(temp, recursive: true); }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }
    }

    private static PackageDriverInspection InspectInf(string infPath, string content, string? rawSource,
        InventorySnapshot snapshot, CancellationToken token)
    {
        string relativeInf = Path.GetRelativePath(content, infPath);
        string infRoot = Path.GetDirectoryName(infPath)!;
        var issues = new List<PackageIssue>();
        var files = new List<PackageFileEvidence>();
        IReadOnlyList<DriverCandidate> candidates = [];
        string? catalog = null;
        int verified = 0;
        int count = 1;
        bool payloadVerified = false;

        PackageDriverInspection Report() => new(relativeInf, catalog, payloadVerified, verified, count,
            issues.AsReadOnly(), candidates) { Files = files.AsReadOnly() };

        if (new FileInfo(infPath).Length > MaxInfBytes)
        {
            issues.Add(new PackageIssue(PackageIssueCode.UnsupportedLayout, relativeInf));
            return Report();
        }

        InfPackageLayout layout;
        try
        {
            using var inf = WindowsInf.Open(infPath);
            layout = InfPackageLayout.Read(inf, token);
            catalog = layout.Catalog is { } name ? DriverPackagePaths.FileName(name) : null;
            if (catalog is not null && !Path.GetExtension(catalog).Equals(".cat", StringComparison.OrdinalIgnoreCase))
                throw new InvalidDataException("The catalog must use the .cat extension.");
        }
        catch (Win32Exception error)
        {
            issues.Add(new PackageIssue(PackageIssueCode.InvalidInf, relativeInf, error.NativeErrorCode));
            return Report();
        }
        catch (InvalidDataException)
        {
            issues.Add(new PackageIssue(PackageIssueCode.UnsupportedLayout, relativeInf));
            return Report();
        }

        if (layout.IsFirmware)
        {
            issues.Add(new PackageIssue(PackageIssueCode.Firmware, relativeInf));
            return Report();
        }

        if (layout.Unsupported)
            issues.Add(new PackageIssue(PackageIssueCode.UnsupportedLayout, relativeInf));

        var members = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase)
        {
            [Path.GetFileName(infPath)] = infPath
        };
        long remaining = MaxRawPackageBytes - new FileInfo(infPath).Length;
        string? catalogPath = catalog is null ? null : Materialize(catalog);
        if (catalogPath is null)
            issues.Add(new PackageIssue(PackageIssueCode.MissingCatalog, catalog));
        foreach (string payload in layout.Payload)
        {
            token.ThrowIfCancellationRequested();
            if (members.ContainsKey(payload) || string.Equals(payload, catalog, StringComparison.OrdinalIgnoreCase))
                continue;
            if (Materialize(payload) is { } path)
                members.Add(payload, path);
            else
                issues.Add(new PackageIssue(PackageIssueCode.MissingFile, payload));
        }
        count = 1 + layout.Payload.Count(path =>
            !string.Equals(path, catalog, StringComparison.OrdinalIgnoreCase) &&
            !string.Equals(path, Path.GetFileName(infPath), StringComparison.OrdinalIgnoreCase));
        foreach (var member in members)
            files.Add(new PackageFileEvidence(member.Key, HashFile(member.Value, token)));
        if (catalogPath is not null)
        {
            files.Add(new PackageFileEvidence(catalog!, HashFile(catalogPath, token)));
            using var trust = new DriverCatalogTrust();
            int error = DriverCatalogTrust.VerifyInf(infPath, catalogPath);
            if (error == 0)
                error = trust.VerifyMember(catalogPath, infPath);
            if (error != 0)
            {
                issues.Add(new PackageIssue(PackageIssueCode.CatalogUntrusted, catalog, error));
            }
            else
            {
                verified = 1;
                foreach (var member in members)
                {
                    token.ThrowIfCancellationRequested();
                    if (member.Value == infPath)
                        continue;
                    int memberError = trust.VerifyMember(catalogPath, member.Value);
                    if (memberError == 0)
                        verified++;
                    else
                        issues.Add(new PackageIssue(PackageIssueCode.NotInCatalog, member.Key, memberError));
                }
                payloadVerified = verified == count && issues.Count == 0;
            }
        }

        try
        {
            candidates = new LocalInfInspection().Inspect(infPath, snapshot, token);
        }
        catch (Win32Exception error)
        {
            issues.Add(new PackageIssue(PackageIssueCode.DeviceMatchUnavailable, relativeInf, error.NativeErrorCode));
        }
        catch (ArgumentException)
        {
            issues.Add(new PackageIssue(PackageIssueCode.DeviceMatchUnavailable, relativeInf));
        }

        return Report();

        string? Materialize(string relative)
        {
            string prepared = DriverPackagePaths.Resolve(infRoot, relative);
            if (File.Exists(prepared))
                return prepared;
            if (rawSource is null)
                return null;
            string original = DriverPackagePaths.Resolve(rawSource, relative);
            if (!File.Exists(original))
                return null;
            Directory.CreateDirectory(Path.GetDirectoryName(prepared)!);
            var length = new FileInfo(original).Length;
            _ = SnapshotFile(original, prepared, remaining, token);
            remaining -= length;
            return prepared;
        }
    }

    private static string SnapshotFile(string source, string destination, long maximumBytes, CancellationToken token)
    {
        using var input = File.OpenRead(source);
        if (input.Length > maximumBytes)
            throw new InvalidDataException("The package exceeds the configured size limit.");
        using var output = new FileStream(destination, FileMode.CreateNew, FileAccess.Write, FileShare.None);
        return ReadDigest(input, output, maximumBytes, token);
    }

    private static string HashFile(string path, CancellationToken token)
    {
        using var input = File.OpenRead(path);
        return ReadDigest(input, null, long.MaxValue, token);
    }

    private static string ReadDigest(Stream input, Stream? output, long maximumBytes, CancellationToken token)
    {
        using var hash = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
        var buffer = new byte[128 * 1024];
        long bytes = 0;
        while (true)
        {
            token.ThrowIfCancellationRequested();
            int read = input.Read(buffer);
            if (read == 0)
                break;
            if (read > maximumBytes - bytes)
                throw new InvalidDataException("The package exceeds the configured size limit.");
            bytes += read;
            hash.AppendData(buffer, 0, read);
            output?.Write(buffer, 0, read);
        }
        return Convert.ToHexString(hash.GetHashAndReset());
    }
}
