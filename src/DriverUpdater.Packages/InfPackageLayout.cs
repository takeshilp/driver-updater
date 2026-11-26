namespace DriverUpdater.Packages;

internal sealed record InfPackageLayout(string? Catalog, IReadOnlyList<string> Payload, bool IsFirmware, bool Unsupported)
{
    private static readonly string[] ExternalDirectives = ["Include", "Needs", "CopyINF", "CopyFilesOnly"];

    internal static InfPackageLayout Read(WindowsInf inf, CancellationToken cancellationToken)
    {
        bool firmware = string.Equals(inf.Value("Version", "Class"), "Firmware", StringComparison.OrdinalIgnoreCase)
            || Guid.TryParse(inf.Value("Version", "ClassGuid"), out var classGuid) &&
                classGuid == new Guid("f2e7dd72-6468-4e36-b6f1-6488f42c1b52");
        var sources = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        AddSources(inf, sources, "SourceDisksFiles.amd64", cancellationToken);
        AddSources(inf, sources, "SourceDisksFiles", cancellationToken);

        bool unsupported = false;
        var copySections = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        var copySources = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        foreach (var section in inf.Sections())
        {
            cancellationToken.ThrowIfCancellationRequested();
            if (section.Equals("Strings", StringComparison.OrdinalIgnoreCase) ||
                section.StartsWith("Strings.", StringComparison.OrdinalIgnoreCase))
            {
                continue;
            }

            if (ExternalDirectives.Any(directive => inf.Value(section, directive) is not null))
                unsupported = true;

            foreach (var line in inf.Lines(section, "CopyFiles"))
            {
                for (uint index = 1; index <= WindowsInf.FieldCount(line); index++)
                {
                    var item = WindowsInf.Field(line, index);
                    if (string.IsNullOrWhiteSpace(item))
                        continue;
                    if (item.StartsWith('@'))
                        copySources.Add(DriverPackagePaths.FileName(item[1..]));
                    else
                        copySections.Add(item);
                }
            }
        }

        foreach (var section in copySections)
        {
            cancellationToken.ThrowIfCancellationRequested();
            var lines = inf.Lines(section).ToArray();
            if (lines.Length == 0)
                unsupported = true;
            foreach (var line in lines)
            {
                var name = WindowsInf.Field(line, 2);
                if (string.IsNullOrWhiteSpace(name))
                    name = WindowsInf.Field(line, 1);
                if (!string.IsNullOrWhiteSpace(name))
                    copySources.Add(DriverPackagePaths.FileName(name));
            }
        }

        unsupported |= copySources.Any(name => !sources.ContainsKey(name));
        return new InfPackageLayout(inf.GetCatalog(), sources.Values.Distinct(StringComparer.OrdinalIgnoreCase).ToArray(),
            firmware, unsupported);
    }

    private static void AddSources(WindowsInf inf, Dictionary<string, string> sources, string section, CancellationToken token)
    {
        foreach (var line in inf.Lines(section))
        {
            token.ThrowIfCancellationRequested();
            var name = WindowsInf.Field(line, 0);
            var disk = WindowsInf.Field(line, 1);
            if (string.IsNullOrWhiteSpace(name) || string.IsNullOrWhiteSpace(disk))
                throw new InvalidDataException("The INF contains an incomplete source file declaration.");
            if (sources.ContainsKey(name))
                continue;

            using var diskLines = inf.Lines("SourceDisksNames.amd64", disk)
                .Concat(inf.Lines("SourceDisksNames", disk)).GetEnumerator();
            if (!diskLines.MoveNext())
                throw new InvalidDataException("The INF refers to an unknown source disk.");

            var diskLine = diskLines.Current;
            var tag = WindowsInf.Field(diskLine, 2);
            if (tag?.EndsWith(".cab", StringComparison.OrdinalIgnoreCase) == true)
                throw new InvalidDataException("Nested source media is not supported.");

            sources.Add(name, DriverPackagePaths.SourcePath(WindowsInf.Field(diskLine, 4),
                WindowsInf.Field(line, 2), name));
        }
    }
}
