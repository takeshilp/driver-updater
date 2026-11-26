using DriverUpdater.Updates;

namespace DriverUpdater.Packages;

public sealed record PackageInspectionResult(string Name, string Sha256, IReadOnlyList<PackageDriverInspection> Drivers);

public sealed record PackageDriverInspection(
    string InfPath,
    string? CatalogName,
    bool FilesVerified,
    int VerifiedFiles,
    int FileCount,
    IReadOnlyList<PackageIssue> Issues,
    IReadOnlyList<DriverCandidate> Candidates)
{
    public IReadOnlyList<PackageFileEvidence> Files { get; init; } = [];
}

public sealed record PackageFileEvidence(string Path, string Sha256);

public sealed record PackageIssue(PackageIssueCode Code, string? Item = null, int? NativeCode = null);

public enum PackageIssueCode
{
    InvalidInf,
    Firmware,
    MissingCatalog,
    CatalogUntrusted,
    MissingFile,
    NotInCatalog,
    UnsupportedLayout,
    DeviceMatchUnavailable
}

public sealed record PackageProgress(PackageProgressStage Stage, long Processed, long? Total);

public enum PackageProgressStage { Downloading, Extracting, Checking }
