namespace DriverUpdater.Inventory;

public sealed record InventorySnapshot(
    ComputerProfile Computer,
    IReadOnlyList<DeviceSnapshot> Devices,
    DateTimeOffset CapturedAt);

public sealed record ComputerProfile(
    string? Manufacturer,
    string? Model,
    string? SystemSku,
    string WindowsVersion,
    string Architecture);

public sealed record DeviceSnapshot(
    string InstanceId,
    string Name,
    string ClassName,
    Guid ClassGuid,
    string? Manufacturer,
    string? DriverProvider,
    string? DriverVersion,
    DateTime? DriverDate,
    string? DriverInfPath,
    IReadOnlyList<string> HardwareIds,
    IReadOnlyList<string> CompatibleIds,
    bool IsPresent,
    uint? ProblemCode,
    string? ParentInstanceId)
{
    public string? Service { get; init; }
}
