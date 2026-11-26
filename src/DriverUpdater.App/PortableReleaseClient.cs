using System.IO;
using System.Net;
using System.Net.Http;
using System.Security.Cryptography;
using System.Text.Json;

namespace DriverUpdater.App;

internal sealed record PortableRelease(Version Version, Uri ArchiveUri, byte[] Sha256, long Size);

internal sealed class PortableReleaseClient
{
    private const string Repository = "takeshilp/driver-updater";
    private const string PublicKey = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEyb6DnxdBgmhy0kDtPWK/PvgsqskWrl2+mj/eXlFvstQCirdtz47EaAYziF82P2kAjxDMnguGi+7Fb+8qihmEgg==";
    private const string ManifestName = "updater-win-x64.manifest.json";
    private const string SignatureName = "updater-win-x64.manifest.sig";
    private const long MaximumArchiveSize = 256L * 1024 * 1024;
    private static readonly Uri LatestRelease = new($"https://api.github.com/repos/{Repository}/releases/latest");
    private static readonly HttpClient Http = new(new SocketsHttpHandler
    {
        AllowAutoRedirect = false,
        UseCookies = false,
        ConnectTimeout = TimeSpan.FromSeconds(8)
    })
    {
        Timeout = Timeout.InfiniteTimeSpan,
        DefaultRequestHeaders = { { "User-Agent", "DriverUpdater" } }
    };

    public async Task<PortableRelease?> FindUpdateAsync(Version currentVersion, CancellationToken cancellationToken)
    {
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        timeout.CancelAfter(TimeSpan.FromSeconds(20));
        CancellationToken token = timeout.Token;
        using var request = new HttpRequestMessage(HttpMethod.Get, LatestRelease);
        request.Headers.Accept.ParseAdd("application/vnd.github+json");
        using HttpResponseMessage response = await Http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, token)
            .ConfigureAwait(false);
        if (response.StatusCode == HttpStatusCode.NotFound)
            return null;

        response.EnsureSuccessStatusCode();
        using JsonDocument release = JsonDocument.Parse(await ReadResponseAsync(response, 1024 * 1024, token)
            .ConfigureAwait(false));
        JsonElement properties = release.RootElement;
        string? tag = properties.GetProperty("tag_name").GetString();
        if (tag is null || !tag.StartsWith('v') || ParseVersion(tag[1..]) is not { } version || version <= currentVersion ||
            properties.GetProperty("draft").GetBoolean() || properties.GetProperty("prerelease").GetBoolean())
            return null;

        JsonElement assets = properties.GetProperty("assets");
        string archiveName = $"DriverUpdater-{version}-win-x64.zip";
        Uri manifestUri = GetAssetUri(assets, tag, ManifestName);
        Uri signatureUri = GetAssetUri(assets, tag, SignatureName);
        Uri archiveUri = GetAssetUri(assets, tag, archiveName);
        byte[] manifest = await ReadAssetAsync(manifestUri, 8192, token).ConfigureAwait(false);
        byte[] signature = await ReadAssetAsync(signatureUri, 128, token).ConfigureAwait(false);
        return ReadManifest(manifest, signature, version, archiveName, archiveUri);
    }

    public async Task DownloadAsync(PortableRelease release, string destination, CancellationToken cancellationToken)
    {
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        timeout.CancelAfter(TimeSpan.FromMinutes(5));
        CancellationToken token = timeout.Token;
        using HttpResponseMessage response = await OpenAssetAsync(release.ArchiveUri, token).ConfigureAwait(false);
        if (response.Content.Headers.ContentLength is long length && length != release.Size)
            throw new InvalidDataException("The release archive size does not match the manifest.");

        await using Stream source = await response.Content.ReadAsStreamAsync(token).ConfigureAwait(false);
        await using var target = new FileStream(destination, FileMode.CreateNew, FileAccess.Write, FileShare.None,
            bufferSize: 81920, useAsync: true);
        using var hash = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
        long size = await CopyBoundedAsync(source, target, release.Size, token, hash).ConfigureAwait(false);
        if (size != release.Size || !CryptographicOperations.FixedTimeEquals(hash.GetHashAndReset(), release.Sha256))
            throw new InvalidDataException("The release archive does not match the signed manifest.");
    }

    internal static Version? ParseVersion(string? text) =>
        Version.TryParse(text, out Version? version) && version.Build >= 0 && version.Revision < 0 &&
        version.ToString(3) == text ? version : null;

    internal static PortableRelease ReadManifest(byte[] manifest, byte[] signature, Version expectedVersion,
        string expectedArchiveName, Uri archiveUri)
    {
        using var verifier = ECDsa.Create();
        byte[] publicKey = Convert.FromBase64String(PublicKey);
        verifier.ImportSubjectPublicKeyInfo(publicKey, out int consumed);
        if (consumed != publicKey.Length || !verifier.VerifyData(manifest, signature, HashAlgorithmName.SHA256,
            DSASignatureFormat.Rfc3279DerSequence))
            throw new CryptographicException("The release manifest signature is invalid.");

        using JsonDocument document = JsonDocument.Parse(manifest);
        JsonElement properties = document.RootElement;
        string? checksum = properties.GetProperty("sha256").GetString();
        long size = properties.GetProperty("size").GetInt64();
        if (ParseVersion(properties.GetProperty("version").GetString()) != expectedVersion ||
            properties.GetProperty("asset").GetString() != expectedArchiveName || size is <= 0 or > MaximumArchiveSize ||
            checksum is not { Length: 64 } || checksum.Any(character => character is not (>= '0' and <= '9' or >= 'A' and <= 'F')))
            throw new InvalidDataException("The signed release manifest is invalid.");

        return new PortableRelease(expectedVersion, archiveUri, Convert.FromHexString(checksum), size);
    }

    internal static async Task<long> CopyBoundedAsync(Stream source, Stream destination, long limit,
        CancellationToken token, IncrementalHash? hash = null)
    {
        byte[] buffer = new byte[81920];
        long total = 0;
        while (true)
        {
            int read = await source.ReadAsync(buffer, token).ConfigureAwait(false);
            if (read == 0)
                return total;

            total += read;
            if (total > limit)
                throw new InvalidDataException("The data exceeds the allowed size.");

            hash?.AppendData(buffer, 0, read);
            await destination.WriteAsync(buffer.AsMemory(0, read), token).ConfigureAwait(false);
        }
    }

    private static Uri GetAssetUri(JsonElement assets, string tag, string name)
    {
        var expected = new Uri($"https://github.com/{Repository}/releases/download/{tag}/{name}");
        foreach (JsonElement asset in assets.EnumerateArray())
        {
            if (asset.GetProperty("name").GetString() == name &&
                asset.GetProperty("browser_download_url").GetString() == expected.AbsoluteUri)
                return expected;
        }

        throw new InvalidDataException("A required release asset is missing.");
    }

    private static async Task<byte[]> ReadAssetAsync(Uri uri, int limit, CancellationToken token)
    {
        using HttpResponseMessage response = await OpenAssetAsync(uri, token).ConfigureAwait(false);
        return await ReadResponseAsync(response, limit, token).ConfigureAwait(false);
    }

    private static async Task<byte[]> ReadResponseAsync(HttpResponseMessage response, int limit, CancellationToken token)
    {
        if (response.Content.Headers.ContentLength > limit)
            throw new InvalidDataException("The response exceeds the allowed size.");

        await using Stream source = await response.Content.ReadAsStreamAsync(token).ConfigureAwait(false);
        using var destination = new MemoryStream();
        await CopyBoundedAsync(source, destination, limit, token).ConfigureAwait(false);
        return destination.ToArray();
    }

    private static async Task<HttpResponseMessage> OpenAssetAsync(Uri uri, CancellationToken token)
    {
        for (int redirect = 0; redirect <= 3; redirect++)
        {
            HttpResponseMessage response = await Http.GetAsync(uri, HttpCompletionOption.ResponseHeadersRead, token)
                .ConfigureAwait(false);
            if (response.IsSuccessStatusCode)
                return response;

            using (response)
            {
                if (response.StatusCode is not (HttpStatusCode.MovedPermanently or HttpStatusCode.Found or
                    HttpStatusCode.SeeOther or HttpStatusCode.TemporaryRedirect or HttpStatusCode.PermanentRedirect))
                    response.EnsureSuccessStatusCode();

                if (response.Headers.Location is not { IsAbsoluteUri: true } next || next.Scheme != Uri.UriSchemeHttps ||
                    !next.IsDefaultPort || next.UserInfo.Length != 0 || next.Fragment.Length != 0 ||
                    next.Host is not ("release-assets.githubusercontent.com" or "objects.githubusercontent.com"))
                    throw new InvalidDataException("The release download redirected to an unexpected address.");

                uri = next;
            }
        }

        throw new InvalidDataException("The release download exceeded the redirect limit.");
    }
}
