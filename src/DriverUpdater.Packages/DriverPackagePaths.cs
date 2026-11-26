namespace DriverUpdater.Packages;

internal static class DriverPackagePaths
{
    internal static string FileName(string name)
    {
        if (name.Length is 0 or > 200 || name is "." or ".." ||
            name.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0 || name.EndsWith(' ') || name.EndsWith('.'))
        {
            throw new InvalidDataException("The INF references an invalid file name.");
        }
        var first = name.Split('.')[0];
        if (first.Equals("CON", StringComparison.OrdinalIgnoreCase) ||
            first.Equals("PRN", StringComparison.OrdinalIgnoreCase) ||
            first.Equals("AUX", StringComparison.OrdinalIgnoreCase) ||
            first.Equals("NUL", StringComparison.OrdinalIgnoreCase) ||
            (first.Length == 4 && "123456789¹²³".Contains(first[3]) &&
                (first.StartsWith("COM", StringComparison.OrdinalIgnoreCase) ||
                 first.StartsWith("LPT", StringComparison.OrdinalIgnoreCase))))
        {
            throw new InvalidDataException("The INF references a reserved Windows name.");
        }
        return name;
    }

    internal static string SourcePath(string? diskPath, string? subdirectory, string name)
    {
        string[] disk = Split(diskPath, allowMediaRoot: true);
        string[] sub = Split(subdirectory, allowMediaRoot: false);
        return Path.Combine(disk.Concat(sub).Append(FileName(name)).ToArray());
    }

    internal static string Resolve(string root, string relative)
    {
        string current = Path.GetFullPath(root);
        RejectReparsePoint(current);
        foreach (var part in Split(relative, allowMediaRoot: false))
        {
            current = Path.Combine(current, part);
            RejectReparsePoint(current);
        }
        return current;
    }

    private static void RejectReparsePoint(string path)
    {
        if ((File.Exists(path) || Directory.Exists(path)) && (File.GetAttributes(path) & FileAttributes.ReparsePoint) != 0)
            throw new InvalidDataException("The package contains a reparse point.");
    }

    private static string[] Split(string? value, bool allowMediaRoot)
    {
        if (string.IsNullOrEmpty(value))
            return [];

        var normalized = value.Replace('/', '\\');
        if (allowMediaRoot && normalized.StartsWith('\\') && !normalized.StartsWith(@"\\"))
            normalized = normalized[1..];
        if (normalized.Length == 0)
            return [];
        return normalized.TrimEnd('\\').Split('\\').Select(FileName).ToArray();
    }
}
