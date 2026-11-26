using DriverUpdater.Inventory;
using DriverUpdater.Updates;

internal static class DriverUpdateChecks
{
    internal static void CheckLocalInf(InventorySnapshot snapshot, string outputDirectory)
    {
        var target = snapshot.Devices.First(device =>
            device.IsPresent && device.ClassName == "System" &&
            device.HardwareIds.Any(IsFixtureSafe));
        var hardwareId = target.HardwareIds.First(IsFixtureSafe);
        var inspector = new LocalInfInspection();
        var folder = Path.Combine(outputDirectory, $"inf-smoke-{Guid.NewGuid():N}");
        Directory.CreateDirectory(folder);
        var path = Path.Combine(folder, "compatibility.inf");

        try
        {
            WriteFixture(path, target, hardwareId.ToLowerInvariant(), "NTamd64");
            var matches = inspector.Inspect(path, snapshot);
            Require(matches.Any(candidate =>
                    candidate.Version == "1.2.3.4" &&
                    candidate.Matches.Any(match =>
                        match.InstanceId == target.InstanceId &&
                        match.Kind == DriverCandidateMatchKind.HardwareId &&
                        string.Equals(match.HardwareIdentifier, hardwareId, StringComparison.OrdinalIgnoreCase))),
                "SetupAPI did not find the exact x64 INF candidate and its driver version.");

            WriteFixture(path, target, hardwareId, "NTarm64");
            Require(inspector.Inspect(path, snapshot).Count == 0,
                "An ARM64-only INF must not match on x64.");

            WriteFixture(path, target, @"ROOT\DRIVERUPDATER_NONEXISTENT_TEST", "NTamd64");
            Require(inspector.Inspect(path, snapshot).Count == 0,
                "An unrelated hardware ID produced a false candidate.");

            var firmware = target with
            {
                ClassName = "Firmware",
                ClassGuid = Guid.Parse("f2e7dd72-6468-4e36-b6f1-6488f42c1b52")
            };
            WriteFixture(path, firmware, @"UEFI\RES_TEST", "NTamd64");
            try
            {
                inspector.Inspect(path, snapshot);
                throw new InvalidOperationException("Firmware INF should be excluded.");
            }
            catch (NotSupportedException) { }

            using var cancellation = new CancellationTokenSource();
            cancellation.Cancel();
            try
            {
                inspector.Inspect(path, snapshot, cancellation.Token);
                throw new InvalidOperationException("A cancelled import must stop.");
            }
            catch (OperationCanceledException) { }
        }
        finally
        {
            File.Delete(path);
            Directory.Delete(folder);
        }

        Console.WriteLine("Local INF: exact ID, incompatible architecture, no match, firmware and cancellation passed.");
    }

    internal static async Task CheckLiveWindowsUpdateAsync(InventorySnapshot snapshot)
    {
        using var cancellation = new CancellationTokenSource(TimeSpan.FromMinutes(2));
        var result = await new WindowsUpdateSearch().SearchAsync(snapshot, cancellation.Token);
        foreach (var candidate in result.Candidates)
        {
            Require(candidate.Source == DriverCandidateSource.WindowsUpdate, "Unexpected source.");
            Require(!string.IsNullOrWhiteSpace(candidate.Title), "An update has no title.");
            Require(candidate.Version is null, "Windows Update metadata must not supply a guessed version.");
            Require(candidate.Matches.All(match => snapshot.Devices.Any(device =>
                device.IsPresent && string.Equals(device.InstanceId, match.InstanceId, StringComparison.OrdinalIgnoreCase)
                && device.HardwareIds.Concat(device.CompatibleIds)
                    .Contains(match.HardwareIdentifier, StringComparer.OrdinalIgnoreCase))),
                "An update contains an unsubstantiated instance match.");
        }

        Console.WriteLine($"Windows Update: {result.Candidates.Count} driver candidates; partial={result.IsPartial}.");
        Console.WriteLine($"{result.Candidates.Count(candidate => candidate.Matches.Count > 0)} candidates matched the inventory.");
    }

    private static bool IsFixtureSafe(string id) =>
        id.Length < 200 && id.All(character => char.IsAsciiLetterOrDigit(character) ||
            character is '\\' or '&' or '_' or '-');

    private static void WriteFixture(string path, DeviceSnapshot device, string hardwareId, string architecture)
    {
        // This fixture contains no binaries, copy directives, or installable service.
        File.WriteAllText(path, $"""
            [Version]
            Signature="$Windows NT$"
            Class={device.ClassName}
            ClassGuid={device.ClassGuid:B}
            Provider=%Provider%
            DriverVer=01/02/2025,1.2.3.4

            [Manufacturer]
            %Provider%=FixtureModels,{architecture}

            [FixtureModels.{architecture}]
            %DisplayName%=Fixture,{hardwareId}

            [Fixture.NT]
            [Fixture.NT.Services]

            [Strings]
            Provider="Updater Smoke Test"
            DisplayName="Read-only INF fixture"
            """);
    }

    private static void Require(bool condition, string message)
    {
        if (!condition)
            throw new InvalidOperationException(message);
    }
}
