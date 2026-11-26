using System.Text.Json;
using DriverUpdater.Inventory;

if (args.Length < 1 || !Directory.Exists(args[0]) ||
    args.Skip(1).Any(option => option is not ("--live-update" or "--live-package")))
    throw new ArgumentException("Provide an existing directory for test output.");

var inventory = new WindowsInventory();
using var cancelled = new CancellationTokenSource();
cancelled.Cancel();
try
{
    inventory.Scan(cancelled.Token);
    throw new InvalidOperationException("A cancelled scan must stop.");
}
catch (OperationCanceledException) { }

var snapshot = inventory.Scan();
Require(snapshot.Devices.Count > 0, "SetupAPI returned no devices.");
Require(snapshot.Devices.Any(device => device.IsPresent), "No present devices were found.");
Require(snapshot.Devices.Any(device => device.IsPresent && device.ProblemCode == 0),
    "No present device returned a healthy status.");
Require(snapshot.Devices.Any(device => !string.IsNullOrEmpty(device.DriverInfPath) &&
    Version.TryParse(device.DriverVersion, out _) && device.DriverDate.HasValue),
    "Could not read the installed driver's INF, version and date on any device.");
Require(snapshot.Devices.Any(device => device.HardwareIds.Count > 0),
    "No device returned a hardware ID.");
Require(snapshot.Devices.All(device =>
    !string.IsNullOrWhiteSpace(device.InstanceId) &&
    !device.HardwareIds.Contains(device.InstanceId, StringComparer.OrdinalIgnoreCase)),
    "An instance ID was empty or treated as a hardware ID.");
Require(snapshot.Devices.Select(device => device.InstanceId)
    .Distinct(StringComparer.OrdinalIgnoreCase).Count() == snapshot.Devices.Count,
    "The inventory returned duplicate instance IDs.");

var exportPath = Path.Combine(args[0], $"inventory-smoke-{Guid.NewGuid():N}.json");
try
{
    var first = new DeviceSnapshot("PRIVATE-INSTANCE-1", "PRIVATE-NAME", "System", Guid.Empty,
        "PRIVATE-MANUFACTURER", "PRIVATE-PROVIDER", "1.2.3.4", null, "PRIVATE-INF",
        ["PRIVATE-HARDWARE"], ["PRIVATE-COMPATIBLE"], true, 0, null);
    var second = first with
    {
        InstanceId = "PRIVATE-INSTANCE-2",
        IsPresent = false,
        ParentInstanceId = "private-instance-1"
    };
    var sample = new InventorySnapshot(
        new ComputerProfile("PRIVATE-OEM", "PRIVATE-MODEL", "PRIVATE-SKU", "Windows", "X64"),
        [first, second], DateTimeOffset.UtcNow);

    await InventoryReport.SaveAsync(sample, exportPath);
    var content = await File.ReadAllTextAsync(exportPath);
    Require(!content.Contains("PRIVATE", StringComparison.OrdinalIgnoreCase),
        "The report exported raw identifiers or private fields.");
    using var report = JsonDocument.Parse(content);
    var devices = report.RootElement.GetProperty("devices");
    Require(devices.GetArrayLength() == 2, "Two same-name devices must remain separate.");
    Require(devices[0].GetProperty("device").GetInt32() != devices[1].GetProperty("device").GetInt32(),
        "Same-name devices received the same diagnostic alias.");
    Require(devices[1].GetProperty("parent").GetInt32() == devices[0].GetProperty("device").GetInt32(),
        "The report lost the parent-child relationship.");
    Require(devices[0].GetProperty("driverVersion").GetString() == "1.2.3.4",
        "The report lost the installed driver version.");

    try
    {
        await InventoryReport.SaveAsync(snapshot, exportPath, cancelled.Token);
        throw new InvalidOperationException("A cancelled export must stop.");
    }
    catch (OperationCanceledException) { }

    Require(await File.ReadAllTextAsync(exportPath) == content,
        "A cancelled export changed the existing report.");
}
finally
{
    File.Delete(exportPath);
}

Console.WriteLine($"Inventory smoke test passed ({snapshot.Devices.Count} devices, " +
    $"{snapshot.Devices.Count(device => device.IsPresent)} present).");
Console.WriteLine("Sanitized report, device identity and cancellation checks passed.");

DriverUpdateChecks.CheckLocalInf(snapshot, args[0]);
if (args.Contains("--live-update", StringComparer.Ordinal))
    await DriverUpdateChecks.CheckLiveWindowsUpdateAsync(snapshot);

await PackagePreparationChecks.CheckAsync(snapshot, args[0], args.Contains("--live-package", StringComparer.Ordinal));

static void Require(bool condition, string message)
{
    if (!condition)
        throw new InvalidOperationException(message);
}
