using System.Text.Json;

namespace DriverUpdater.Inventory;

public static class InventoryReport
{
    private static readonly JsonSerializerOptions JsonOptions = new(JsonSerializerDefaults.Web)
    {
        WriteIndented = true
    };

    public static async Task SaveAsync(
        InventorySnapshot snapshot, string path, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(snapshot);
        ArgumentException.ThrowIfNullOrWhiteSpace(path);
        cancellationToken.ThrowIfCancellationRequested();

        var destination = Path.GetFullPath(path);
        var temporary = Path.Combine(Path.GetDirectoryName(destination)!, $".{Guid.NewGuid():N}.tmp");
        var aliases = new Dictionary<string, int>(StringComparer.OrdinalIgnoreCase);
        for (var index = 0; index < snapshot.Devices.Count; index++)
            aliases.TryAdd(snapshot.Devices[index].InstanceId, index + 1);

        var report = new
        {
            SchemaVersion = 1,
            CapturedAt = snapshot.CapturedAt,
            Computer = new { snapshot.Computer.WindowsVersion, snapshot.Computer.Architecture },
            Devices = snapshot.Devices.Select(device => new
            {
                Device = aliases[device.InstanceId],
                Parent = device.ParentInstanceId is { } parent && aliases.TryGetValue(parent, out var alias)
                    ? (int?)alias
                    : null,
                device.ClassGuid,
                device.IsPresent,
                device.ProblemCode,
                DriverVersion = Version.TryParse(device.DriverVersion, out var version) ? version.ToString() : null,
                device.DriverDate,
                HasDriverPackage = !string.IsNullOrEmpty(device.DriverInfPath),
                HardwareIdCount = device.HardwareIds.Count,
                CompatibleIdCount = device.CompatibleIds.Count
            })
        };

        var created = false;
        try
        {
            await using (var stream = new FileStream(temporary, FileMode.CreateNew, FileAccess.Write,
                FileShare.None, bufferSize: 4096, useAsync: true))
            {
                created = true;
                await JsonSerializer.SerializeAsync(stream, report, JsonOptions, cancellationToken)
                    .ConfigureAwait(false);
            }

            cancellationToken.ThrowIfCancellationRequested();
            File.Move(temporary, destination, overwrite: true);
        }
        finally
        {
            if (created)
                File.Delete(temporary);
        }
    }
}
