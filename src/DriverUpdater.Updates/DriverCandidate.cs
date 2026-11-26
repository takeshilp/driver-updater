namespace DriverUpdater.Updates;

public sealed record DriverCandidate(
    DriverCandidateSource Source,
    string Title,
    string? Provider,
    string? Version,
    DateTime? Date,
    string? DriverClass,
    bool? IsOptional,
    IReadOnlyList<DriverCandidateMatch> Matches);

public enum DriverCandidateSource { WindowsUpdate, LocalInf }

public sealed record DriverCandidateMatch(
    string InstanceId, string DeviceName, string HardwareIdentifier, DriverCandidateMatchKind Kind);

public enum DriverCandidateMatchKind { HardwareId, CompatibleId, WindowsMatch }
