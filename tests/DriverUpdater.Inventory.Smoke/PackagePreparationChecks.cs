using System.IO.Compression;
using System.Security.Cryptography;
using DriverUpdater.Inventory;
using DriverUpdater.Packages;

internal static class PackagePreparationChecks
{
    internal static async Task CheckAsync(InventorySnapshot snapshot, string output, bool live)
    {
        string folder = Directory.CreateDirectory(Path.Combine(output, $"package-test-{Guid.NewGuid():N}")).FullName;
        try
        {
            var package = new PackagePreparation();
            string inf = Path.Combine(folder, "demo.inf");
            const string fixture = """
                [Version]
                Signature="$Windows NT$"
                Class=System
                ClassGuid={4D36E97D-E325-11CE-BFC1-08002BE10318}
                Provider="DriverUpdater Test"
                CatalogFile=demo.cat
                DriverVer=01/02/2025,1.2.3.4
                [Manufacturer]
                "DriverUpdater Test"=Models,NTamd64
                [Models.NTamd64]
                "DriverUpdater Test"=Install,ROOT\DRIVERUPDATER_TEST_FIXTURE
                [Install.NT]
                CopyFiles=@demo.bin
                [SourceDisksNames]
                1="Test",,,\payload
                [SourceDisksFiles]
                demo.bin=1,files
                """;
            File.WriteAllText(inf, fixture);
            var missing = (await package.InspectLocalAsync(inf, folder, snapshot)).Drivers.Single();
            Require(!missing.FilesVerified && missing.Issues.Any(item => item.Code == PackageIssueCode.MissingCatalog) &&
                missing.Issues.Any(item => item.Code == PackageIssueCode.MissingFile), "Missing dependencies were not reported.");

            string zip = Path.Combine(folder, "fixture.zip");
            using (var archive = ZipFile.Open(zip, ZipArchiveMode.Create))
            {
                Write(archive, "demo.inf", fixture);
                Write(archive, "demo.cat", "not a signed catalog");
                Write(archive, "payload/files/demo.bin", "content");
            }
            var parsed = await package.InspectLocalAsync(zip, folder, snapshot);
            var rejected = parsed.Drivers.Single();
            Require(!rejected.FilesVerified && rejected.Issues.Any(item => item.Code == PackageIssueCode.CatalogUntrusted),
                "A forged catalog was accepted.");
            Require(rejected.Files.Any(file => file.Path.EndsWith("demo.bin", StringComparison.OrdinalIgnoreCase)
                && file.Sha256 == Convert.ToHexString(SHA256.HashData("content"u8))), "Payload evidence did not bind the bytes.");

            string traversal = Path.Combine(folder, "traversal.zip");
            using (var archive = ZipFile.Open(traversal, ZipArchiveMode.Create))
            {
                Write(archive, "../outside.txt", "should not be created");
                Write(archive, "demo.inf", fixture);
            }
            try
            {
                await package.InspectLocalAsync(traversal, folder, snapshot);
                throw new InvalidOperationException("The extraction accepted a traversal path.");
            }
            catch (InvalidDataException) { }

            Require(!Directory.EnumerateFiles(folder, "outside.txt", SearchOption.AllDirectories).Any(),
                "Archive extraction wrote an escaping file.");
            Require(!Directory.EnumerateDirectories(folder, "inspect-*").Any(), "Inspection left staging files.");
            Console.WriteLine("Package tests passed: source layout, missing files, untrusted CAT, SHA-256, ZIP traversal.");

            if (live)
            {
                var url = new Uri("https://catalog.s.download.windowsupdate.com/c/msdownload/update/driver/drvs/2026/09/198be947-9a34-4963-88e0-81d1b318ef58_2dc8cbca94e1148791666e6d0703a36b9abba48a.cab");
                using var cancel = new CancellationTokenSource(TimeSpan.FromMinutes(2));
                var report = await package.DownloadAndInspectAsync(url, folder, snapshot, cancellationToken: cancel.Token);
                foreach (var driver in report.Drivers.Take(8))
                {
                    Console.WriteLine($"{driver.InfPath}: {driver.VerifiedFiles}/{driver.FileCount} verified, CAT {driver.CatalogName}");
                    foreach (var issue in driver.Issues.Take(5))
                        Console.WriteLine($"  {issue.Code}: {issue.Item} [{issue.NativeCode:X8}]");
                }
                Require(report.Drivers.Any(item => item.FilesVerified), "No signed INF passed verification.");
                string cabinet = await new PackageDownloader().DownloadAsync(url, folder, cancellationToken: cancel.Token);
                string extracted = Directory.CreateDirectory(Path.Combine(folder, "tamper-test")).FullName;
                PackageArchive.Extract(cabinet, extracted, cancellationToken: cancel.Token);
                var verifiedDriver = report.Drivers.First(item => item.FilesVerified);
                var payload = verifiedDriver.Files.First(item => !item.Path.EndsWith(".inf", StringComparison.OrdinalIgnoreCase)
                    && !item.Path.EndsWith(".cat", StringComparison.OrdinalIgnoreCase));
                string extractedInf = Path.Combine(extracted, verifiedDriver.InfPath);
                string member = Path.Combine(Path.GetDirectoryName(extractedInf)!, payload.Path);
                File.WriteAllText(member, "modified fixture payload");
                var changed = (await package.InspectLocalAsync(extractedInf, folder, snapshot,
                    cancellationToken: cancel.Token)).Drivers.Single();
                Require(!changed.FilesVerified && changed.Issues.Any(issue => issue.Code == PackageIssueCode.NotInCatalog &&
                    string.Equals(issue.Item, payload.Path, StringComparison.OrdinalIgnoreCase)),
                    "A tampered catalog member was accepted.");
                Console.WriteLine("Official CAB download and Windows catalog verification passed. Tampered member rejected.");
            }
        }
        finally
        {
            Directory.Delete(folder, recursive: true);
        }
    }

    private static void Write(ZipArchive zip, string name, string content)
    {
        using var writer = new StreamWriter(zip.CreateEntry(name).Open());
        writer.Write(content);
    }

    private static void Require(bool condition, string message)
    {
        if (!condition)
            throw new InvalidOperationException(message);
    }
}
