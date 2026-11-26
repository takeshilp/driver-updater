using System.Buffers;
using System.Diagnostics;
using System.Globalization;
using System.Net;
using System.Net.Http.Headers;
using System.Security.Cryptography;
using System.Text;

namespace DriverUpdater.Packages;

public sealed class PackageDownloader
{
    private const long MaximumDownloadSize = 2L * 1024 * 1024 * 1024;
    private const int BufferSize = 128 * 1024;
    private const int MaximumRedirects = 8;
    private static readonly TimeSpan ReadTimeout = TimeSpan.FromSeconds(45);
    private static readonly string[] MicrosoftDomains =
        ["windowsupdate.com", "update.microsoft.com", "download.microsoft.com"];
    private static readonly HashSet<string> VendorHosts = new(StringComparer.OrdinalIgnoreCase)
    {
        "dl.dell.com", "downloads.dell.com",
        "download.lenovo.com", "download.lenovo.com.cn",
        "ftp.hp.com", "ftp.ext.hp.com",
        "dlcdnet.asus.com", "dlcdnets.asus.com"
    };
    private static readonly HttpClient DefaultClient = new(new SocketsHttpHandler
    {
        AllowAutoRedirect = false,
        AutomaticDecompression = DecompressionMethods.None,
        UseCookies = false,
        ConnectTimeout = TimeSpan.FromSeconds(15)
    })
    {
        Timeout = ReadTimeout
    };

    private readonly HttpClient _client;

    public PackageDownloader() : this(DefaultClient)
    {
    }

    internal PackageDownloader(HttpClient client)
    {
        _client = client;
    }

    public static bool IsSupportedUri(Uri uri)
    {
        if (!uri.IsAbsoluteUri || !string.Equals(uri.Scheme, Uri.UriSchemeHttps, StringComparison.Ordinal) ||
            !uri.IsDefaultPort || uri.UserInfo.Length != 0 || uri.HostNameType != UriHostNameType.Dns)
            return false;

        string host = uri.IdnHost;
        return VendorHosts.Contains(host) || MicrosoftDomains.Any(domain =>
            host.Equals(domain, StringComparison.OrdinalIgnoreCase) ||
            host.EndsWith("." + domain, StringComparison.OrdinalIgnoreCase));
    }

    public async Task<string> DownloadAsync(
        Uri uri, string workDirectory, IProgress<PackageProgress>? progress = null,
        CancellationToken cancellationToken = default)
    {
        if (!IsSupportedUri(uri))
            throw new ArgumentException("The package URL must use HTTPS and an approved download host.", nameof(uri));

        cancellationToken.ThrowIfCancellationRequested();
        string directory = Path.GetFullPath(workDirectory);
        Directory.CreateDirectory(directory);
        RejectReparsePoint(directory);
        string cachePath = Path.Combine(directory, ResourceKey(uri));
        string partPath = cachePath + ".part";
        string resumePath = cachePath + ".resume";
        using FileStream packageLock = await AcquireLockAsync(cachePath + ".lock", cancellationToken)
            .ConfigureAwait(false);
        RejectReparsePoint(partPath);
        RejectReparsePoint(resumePath);

        string extension;
        using (var part = new FileStream(partPath, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None,
                   BufferSize, FileOptions.Asynchronous))
        {
            ResumeInfo? resume = part.Length is > 0 and <= MaximumDownloadSize ? ReadResumeInfo(resumePath) : null;
            if (resume?.Total is long savedTotal && savedTotal < part.Length)
                resume = null;

            await FillPartAsync(uri, part, resumePath, resume, progress, cancellationToken).ConfigureAwait(false);
            cancellationToken.ThrowIfCancellationRequested();
            part.Position = 0;
            try
            {
                extension = PackageArchive.ReadExtension(part);
            }
            catch (InvalidDataException)
            {
                ResetPart(part, resumePath);
                throw;
            }
        }

        cancellationToken.ThrowIfCancellationRequested();
        string completedPath = Path.Combine(directory, Guid.NewGuid().ToString("N") + extension);
        File.Delete(resumePath);
        File.Move(partPath, completedPath);
        return completedPath;
    }

    private async Task FillPartAsync(
        Uri uri, FileStream part, string resumePath, ResumeInfo? resume, IProgress<PackageProgress>? progress,
        CancellationToken cancellationToken)
    {
        long offset = resume is null ? 0 : part.Length;
        while (true)
        {
            var (response, finalUri, rangeSent) =
                await SendAsync(uri, resume, offset, cancellationToken).ConfigureAwait(false);
            using (response)
            {
                string resource = ResourceKey(finalUri);
                EntityTagHeaderValue? validator = StrongETag(response.Headers.ETag);
                ContentRangeHeaderValue? range = response.Content.Headers.ContentRange;
                long? contentLength = response.Content.Headers.ContentLength;

                if (response.StatusCode == HttpStatusCode.RequestedRangeNotSatisfiable && rangeSent)
                {
                    if (range is { HasRange: false, Length: long total } && IsByteRange(range) &&
                        total == offset && (resume!.Total is null || resume.Total == total) &&
                        resume.ETag.Equals(validator))
                    {
                        progress?.Report(new PackageProgress(PackageProgressStage.Downloading, offset, offset));
                        return;
                    }

                    ResetPart(part, resumePath);
                    resume = null;
                    offset = 0;
                    continue;
                }

                response.EnsureSuccessStatusCode();
                EnsureIdentityEncoding(response);
                long? fullLength;
                if (response.StatusCode == HttpStatusCode.PartialContent && rangeSent)
                {
                    if (range is not { From: long start, To: long end, Length: long total } || !IsByteRange(range) ||
                        start != offset || total <= offset || total > MaximumDownloadSize || end != total - 1 ||
                        (contentLength is long remaining && remaining != total - start) ||
                        (resume!.Total is long savedTotal && savedTotal != total) || !resume.ETag.Equals(validator))
                    {
                        ResetPart(part, resumePath);
                        resume = null;
                        offset = 0;
                        continue;
                    }

                    fullLength = total;
                }
                else if (response.StatusCode == HttpStatusCode.OK && !response.Content.Headers.Contains("Content-Range"))
                {
                    if (contentLength is <= 0 or > MaximumDownloadSize)
                        throw new InvalidDataException("The package download has an invalid size.");

                    ResetPart(part, resumePath);
                    offset = 0;
                    fullLength = contentLength;
                }
                else
                {
                    throw new InvalidDataException("The package server returned an unexpected response.");
                }

                if (validator is not null)
                    WriteResumeInfo(resumePath, new ResumeInfo(resource, validator, fullLength));

                part.Position = offset;
                await CopyResponseAsync(response, part, offset, fullLength, progress, cancellationToken)
                    .ConfigureAwait(false);
                return;
            }
        }
    }

    private async Task<(HttpResponseMessage Response, Uri FinalUri, bool RangeSent)> SendAsync(
        Uri originalUri, ResumeInfo? resume, long offset, CancellationToken cancellationToken)
    {
        Uri uri = originalUri;
        for (int redirects = 0; redirects <= MaximumRedirects; redirects++)
        {
            if (!IsSupportedUri(uri))
                throw new InvalidDataException("The package server redirected to an unapproved URL.");

            using var request = new HttpRequestMessage(HttpMethod.Get, uri);
            request.Headers.AcceptEncoding.Add(new StringWithQualityHeaderValue("identity"));
            bool rangeSent = resume is not null && ResourceKey(uri) == resume.Resource;
            if (rangeSent)
            {
                request.Headers.Range = new RangeHeaderValue(offset, null);
                request.Headers.IfRange = new RangeConditionHeaderValue(resume!.ETag);
            }

            var response = await _client.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, cancellationToken)
                .ConfigureAwait(false);
            if (response.StatusCode is not (HttpStatusCode.MovedPermanently or HttpStatusCode.Redirect or
                HttpStatusCode.SeeOther or HttpStatusCode.TemporaryRedirect or HttpStatusCode.PermanentRedirect))
                return (response, uri, rangeSent);

            using (response)
            {
                if (response.Headers.Location is not Uri location || !Uri.TryCreate(uri, location, out Uri? next))
                    throw new InvalidDataException("The package server returned an invalid redirect.");

                uri = next;
            }
        }

        throw new InvalidDataException("The package server returned too many redirects.");
    }

    private static bool IsByteRange(ContentRangeHeaderValue range) =>
        string.Equals(range.Unit, "bytes", StringComparison.OrdinalIgnoreCase);

    private static void EnsureIdentityEncoding(HttpResponseMessage response)
    {
        if (response.Content.Headers.ContentEncoding.Any(
                encoding => !string.Equals(encoding, "identity", StringComparison.OrdinalIgnoreCase)))
            throw new InvalidDataException("The package server returned an unsupported content encoding.");
    }

    private static async Task CopyResponseAsync(
        HttpResponseMessage response, FileStream part, long offset, long? fullLength,
        IProgress<PackageProgress>? progress, CancellationToken cancellationToken)
    {
        using Stream body = await response.Content.ReadAsStreamAsync(cancellationToken).ConfigureAwait(false);
        byte[] buffer = ArrayPool<byte>.Shared.Rent(BufferSize);
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        long processed = offset;
        long limit = fullLength ?? MaximumDownloadSize;
        var reporting = Stopwatch.StartNew();
        try
        {
            progress?.Report(new PackageProgress(PackageProgressStage.Downloading, offset, fullLength));
            while (true)
            {
                timeout.CancelAfter(ReadTimeout);
                int read = await body.ReadAsync(buffer.AsMemory(0, BufferSize), timeout.Token).ConfigureAwait(false);
                timeout.CancelAfter(Timeout.InfiniteTimeSpan);
                if (read == 0)
                    break;

                if (read > limit - processed)
                    throw new InvalidDataException("The package download exceeds its expected size.");

                await part.WriteAsync(buffer.AsMemory(0, read), cancellationToken).ConfigureAwait(false);
                processed += read;
                if (reporting.ElapsedMilliseconds >= 125)
                {
                    progress?.Report(new PackageProgress(PackageProgressStage.Downloading, processed, fullLength));
                    reporting.Restart();
                }
            }

            if (processed == 0 || (fullLength.HasValue && fullLength != processed))
                throw new InvalidDataException("The package download is incomplete.");

            part.Flush(flushToDisk: true);
            progress?.Report(new PackageProgress(PackageProgressStage.Downloading, processed, processed));
        }
        catch (OperationCanceledException exception) when (!cancellationToken.IsCancellationRequested)
        {
            throw new TimeoutException("The package download stopped responding.", exception);
        }
        finally
        {
            ArrayPool<byte>.Shared.Return(buffer);
        }
    }

    private static EntityTagHeaderValue? StrongETag(EntityTagHeaderValue? value) =>
        value is { IsWeak: false, Tag: not "*" } ? value : null;

    private static string ResourceKey(Uri uri) => Convert.ToHexString(SHA256.HashData(
        Encoding.UTF8.GetBytes(uri.GetComponents(UriComponents.HttpRequestUrl, UriFormat.UriEscaped))));

    private static ResumeInfo? ReadResumeInfo(string path)
    {
        var file = new FileInfo(path);
        if (!file.Exists || file.Length > 8192)
            return null;

        string[] lines = File.ReadAllLines(path);
        if (lines is not [string resource, string tag, string total] ||
            resource.Length != 64 || !EntityTagHeaderValue.TryParse(tag, out var parsed) ||
            StrongETag(parsed) is not EntityTagHeaderValue etag)
            return null;

        if (total.Length == 0)
            return new ResumeInfo(resource, etag, null);

        return long.TryParse(total, NumberStyles.None, CultureInfo.InvariantCulture, out long length) &&
            length is > 0 and <= MaximumDownloadSize ? new ResumeInfo(resource, etag, length) : null;
    }

    private static void WriteResumeInfo(string path, ResumeInfo info)
    {
        string temporaryPath = path + "." + Guid.NewGuid().ToString("N") + ".tmp";
        string[] lines = [info.Resource, info.ETag.ToString(), info.Total?.ToString(CultureInfo.InvariantCulture) ?? ""];
        try
        {
            using (var metadata = new FileStream(temporaryPath, FileMode.CreateNew, FileAccess.Write, FileShare.None))
            {
                metadata.Write(Encoding.UTF8.GetBytes(string.Join("\n", lines) + "\n"));
                metadata.Flush(flushToDisk: true);
            }

            File.Move(temporaryPath, path, overwrite: true);
        }
        finally
        {
            File.Delete(temporaryPath);
        }
    }

    private static void ResetPart(FileStream part, string resumePath)
    {
        File.Delete(resumePath);
        part.SetLength(0);
        part.Flush(flushToDisk: true);
    }

    private static async Task<FileStream> AcquireLockAsync(string path, CancellationToken cancellationToken)
    {
        while (true)
        {
            cancellationToken.ThrowIfCancellationRequested();
            RejectReparsePoint(path);
            try
            {
                return new FileStream(path, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None);
            }
            catch (IOException exception) when ((exception.HResult & 0xffff) is 32 or 33)
            {
                await Task.Delay(200, cancellationToken).ConfigureAwait(false);
            }
        }
    }

    private static void RejectReparsePoint(string path)
    {
        if (Path.Exists(path) && File.GetAttributes(path).HasFlag(FileAttributes.ReparsePoint))
            throw new IOException("A download path refers to a reparse point.");
    }

    private sealed record ResumeInfo(string Resource, EntityTagHeaderValue ETag, long? Total);
}
