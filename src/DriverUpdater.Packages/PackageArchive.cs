using System.Buffers;
using System.Buffers.Binary;
using System.ComponentModel;
using System.Diagnostics;
using System.IO.Compression;
using System.Runtime.ExceptionServices;
using System.Runtime.InteropServices;

namespace DriverUpdater.Packages;

internal static class PackageArchive
{
    private const int MaximumEntries = 20_000;
    private const int MaximumPaths = 40_000;
    private const int MaximumCentralDirectorySize = 32 * 1024 * 1024;
    private const int MaximumPathLength = 260;
    private const int MaximumComponentLength = 255;
    private const long MaximumPackageSize = 2L * 1024 * 1024 * 1024;
    private const long MaximumExtractedSize = 4L * 1024 * 1024 * 1024;
    private const int BufferSize = 128 * 1024;
    private const uint FileInCabinetNotification = 0x11;
    private const uint NeedNewCabinetNotification = 0x12;
    private const uint FileExtractedNotification = 0x13;
    private const uint AbortFileOperation = 0;
    private const uint PerformFileOperation = 1;
    private const uint InvalidCabinetError = 13;
    private static readonly int CabinetTargetOffset = Marshal.OffsetOf<CabinetFileInfo>(
        nameof(CabinetFileInfo.FullTargetName)).ToInt32();
    private static readonly uint[] Crc32Table = BuildCrc32Table();
    private static readonly SearchValues<char> InvalidNameCharacters = SearchValues.Create("<>:\"|?*");
    private static readonly HashSet<string> ReservedNames = new(StringComparer.OrdinalIgnoreCase)
    {
        "CON", "PRN", "AUX", "NUL", "CLOCK$", "CONIN$", "CONOUT$",
        "COM0", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
        "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
        "COM¹", "COM²", "COM³", "LPT¹", "LPT²", "LPT³"
    };

    internal static void Extract(
        string path, string destination, IProgress<PackageProgress>? progress = null,
        CancellationToken cancellationToken = default)
    {
        cancellationToken.ThrowIfCancellationRequested();
        path = Path.GetFullPath(path);
        string root = Path.TrimEndingDirectorySeparator(Path.GetFullPath(destination));
        FileAttributes attributes = File.GetAttributes(root);
        if ((attributes & (FileAttributes.Directory | FileAttributes.ReparsePoint)) != FileAttributes.Directory ||
            Directory.EnumerateFileSystemEntries(root).Any())
            throw new IOException("Archive extraction requires an empty directory without a reparse point.");

        using var input = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read);
        if (input.Length > MaximumPackageSize)
            throw new InvalidDataException("The archive exceeds the allowed package size.");

        string extension = ReadExtension(input);
        input.Position = 0;
        var targets = new ExtractionTargets(root);
        if (extension == ".zip")
            ExtractZip(input, targets, progress, cancellationToken);
        else
            ExtractCabinet(path, input, targets, progress, cancellationToken);
    }

    internal static string ReadExtension(Stream input)
    {
        Span<byte> signature = stackalloc byte[4];
        if (input.ReadAtLeast(signature, signature.Length, throwOnEndOfStream: false) == signature.Length)
        {
            if (signature.SequenceEqual("MSCF"u8))
                return ".cab";

            if (BinaryPrimitives.ReadUInt32LittleEndian(signature) is 0x04034b50 or 0x06054b50)
                return ".zip";
        }

        throw new InvalidDataException("The package is not a supported ZIP or CAB archive.");
    }

    private static void ExtractZip(
        Stream input, ExtractionTargets targets, IProgress<PackageProgress>? progress,
        CancellationToken cancellationToken)
    {
        CheckZipDirectoryBounds(input);
        using var archive = new ZipArchive(input, ZipArchiveMode.Read, leaveOpen: true);
        if (archive.Entries.Count > MaximumEntries)
            throw new InvalidDataException("The archive contains too many entries.");

        var entries = new List<(ZipArchiveEntry Entry, string Path, bool Directory)>(archive.Entries.Count);
        long total = 0;
        foreach (ZipArchiveEntry entry in archive.Entries)
        {
            cancellationToken.ThrowIfCancellationRequested();
            int attributes = entry.ExternalAttributes;
            int unixFileType = (attributes >> 16) & 0xf000;
            if (unixFileType is not (0 or 0x4000 or 0x8000) ||
                (attributes & (int)FileAttributes.ReparsePoint) != 0)
                throw new InvalidDataException("The archive contains a link or a special file.");

            bool hasDirectorySuffix = entry.FullName.EndsWith('/') || entry.FullName.EndsWith('\\');
            bool isDirectory = hasDirectorySuffix || unixFileType == 0x4000 ||
                (attributes & (int)FileAttributes.Directory) != 0;
            if (isDirectory && (entry.Length != 0 || unixFileType == 0x8000))
                throw new InvalidDataException("The archive contains an invalid directory entry.");

            string name = hasDirectorySuffix ? entry.FullName[..^1] : entry.FullName;
            string path = targets.Add(name, isDirectory, entry.Length);
            entries.Add((entry, path, isDirectory));
            total += entry.Length;
        }

        byte[] buffer = ArrayPool<byte>.Shared.Rent(BufferSize);
        long processed = 0;
        var reporting = Stopwatch.StartNew();
        try
        {
            progress?.Report(new PackageProgress(PackageProgressStage.Extracting, 0, total));
            foreach (var (entry, path, directory) in entries)
            {
                cancellationToken.ThrowIfCancellationRequested();
                if (directory)
                {
                    Directory.CreateDirectory(path);
                    continue;
                }

                Directory.CreateDirectory(Path.GetDirectoryName(path)!);
                using Stream source = entry.Open();
                using var target = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None);
                long copied = 0;
                uint checksum = uint.MaxValue;
                int read;
                while ((read = source.Read(buffer, 0, BufferSize)) != 0)
                {
                    cancellationToken.ThrowIfCancellationRequested();
                    if (read > entry.Length - copied)
                        throw new InvalidDataException("A ZIP entry exceeds its declared size.");

                    target.Write(buffer, 0, read);
                    foreach (byte value in buffer.AsSpan(0, read))
                        checksum = Crc32Table[(checksum ^ value) & 0xff] ^ (checksum >> 8);

                    copied += read;
                    processed += read;
                    if (reporting.ElapsedMilliseconds >= 125)
                    {
                        progress?.Report(new PackageProgress(PackageProgressStage.Extracting, processed, total));
                        reporting.Restart();
                    }
                }

                if (copied != entry.Length || ~checksum != entry.Crc32)
                    throw new InvalidDataException("A ZIP entry failed its length or checksum check.");
            }
        }
        finally
        {
            ArrayPool<byte>.Shared.Return(buffer);
        }

        progress?.Report(new PackageProgress(PackageProgressStage.Extracting, total, total));
    }

    private static void CheckZipDirectoryBounds(Stream input)
    {
        const int EndRecordLength = 22;
        const int LocatorLength = 20;
        int tailLength = (int)Math.Min(input.Length, EndRecordLength + ushort.MaxValue);
        byte[] tail = new byte[tailLength];
        input.Position = input.Length - tailLength;
        input.ReadExactly(tail);

        // Bound the central directory before ZipArchive materializes its entry objects and names.
        for (int index = tailLength - EndRecordLength; index >= 0; index--)
        {
            ReadOnlySpan<byte> record = tail.AsSpan(index);
            if (BinaryPrimitives.ReadUInt32LittleEndian(record) != 0x06054b50)
                continue;

            if (BinaryPrimitives.ReadUInt16LittleEndian(record[20..]) != record.Length - EndRecordLength)
                throw new InvalidDataException("The ZIP end record has an invalid comment length.");

            uint diskNumbers = BinaryPrimitives.ReadUInt32LittleEndian(record[4..]);
            if (diskNumbers is not (0 or uint.MaxValue))
                throw new InvalidDataException("Multi-volume ZIP archives are unsupported.");

            long count = BinaryPrimitives.ReadUInt16LittleEndian(record[10..]);
            long offset = BinaryPrimitives.ReadUInt32LittleEndian(record[16..]);
            long endOffset = input.Length - tailLength + index;
            if (diskNumbers == uint.MaxValue || count == ushort.MaxValue || offset == uint.MaxValue)
            {
                Span<byte> locator = stackalloc byte[LocatorLength];
                if (endOffset < LocatorLength)
                    throw new InvalidDataException("The ZIP64 locator is missing.");

                input.Position = endOffset - LocatorLength;
                input.ReadExactly(locator);
                long zip64Offset = BinaryPrimitives.ReadInt64LittleEndian(locator[8..]);
                if (BinaryPrimitives.ReadUInt32LittleEndian(locator) != 0x07064b50 ||
                    BinaryPrimitives.ReadUInt32LittleEndian(locator[4..]) != 0 ||
                    BinaryPrimitives.ReadUInt32LittleEndian(locator[16..]) != 1 ||
                    zip64Offset < 0 || zip64Offset > endOffset - LocatorLength - 56)
                    throw new InvalidDataException("The ZIP64 locator is invalid.");

                Span<byte> zip64 = stackalloc byte[56];
                input.Position = zip64Offset;
                input.ReadExactly(zip64);
                if (BinaryPrimitives.ReadUInt32LittleEndian(zip64) != 0x06064b50 ||
                    BinaryPrimitives.ReadUInt64LittleEndian(zip64[16..]) != 0)
                    throw new InvalidDataException("The ZIP64 end record is invalid.");

                count = BinaryPrimitives.ReadInt64LittleEndian(zip64[32..]);
                offset = BinaryPrimitives.ReadInt64LittleEndian(zip64[48..]);
            }

            if (count is < 0 or > MaximumEntries || offset < 0 || offset > endOffset ||
                endOffset - offset > MaximumCentralDirectorySize)
                throw new InvalidDataException("The ZIP central directory exceeds the allowed limits.");

            input.Position = 0;
            return;
        }

        throw new InvalidDataException("The ZIP end record is missing.");
    }

    private static uint[] BuildCrc32Table()
    {
        var table = new uint[256];
        for (uint index = 0; index < table.Length; index++)
        {
            uint value = index;
            for (int bit = 0; bit < 8; bit++)
                value = (value >> 1) ^ ((value & 1) == 0 ? 0 : 0xedb88320);

            table[index] = value;
        }

        return table;
    }

    private static void ExtractCabinet(
        string path, Stream input, ExtractionTargets targets, IProgress<PackageProgress>? progress,
        CancellationToken cancellationToken)
    {
        if (!OperatingSystem.IsWindows())
            throw new PlatformNotSupportedException("CAB extraction requires Windows.");

        Span<byte> header = stackalloc byte[36];
        if (input.ReadAtLeast(header, header.Length, throwOnEndOfStream: false) != header.Length)
            throw new InvalidDataException("The CAB header is incomplete.");

        long cabinetLength = BinaryPrimitives.ReadUInt32LittleEndian(header[8..]);
        int count = BinaryPrimitives.ReadUInt16LittleEndian(header[28..]);
        int flags = BinaryPrimitives.ReadUInt16LittleEndian(header[30..]);
        if (cabinetLength < header.Length || cabinetLength > input.Length || count > MaximumEntries ||
            (flags & 3) != 0 || path.Length >= MaximumPathLength)
            throw new InvalidDataException("The CAB header, size or path is unsupported.");

        ExceptionDispatchInfo? callbackError = null;
        (string Temporary, string Destination, long Length)? pending = null;
        long processed = 0;
        int extractedCount = 0;
        var reporting = Stopwatch.StartNew();
        CabinetCallback callback = (_, notification, parameter, _) =>
        {
            try
            {
                cancellationToken.ThrowIfCancellationRequested();
                switch (notification)
                {
                    case NeedNewCabinetNotification:
                        throw new InvalidDataException("Multi-volume CAB archives are unsupported.");
                    case FileInCabinetNotification:
                        if (pending.HasValue || extractedCount >= count)
                            throw new InvalidDataException("The CAB file count does not match its header.");

                        var entry = Marshal.PtrToStructure<CabinetFileInfo>(parameter);
                        if ((entry.DosAttributes & ((int)FileAttributes.ReparsePoint |
                            (int)FileAttributes.Directory)) != 0)
                            throw new InvalidDataException("The CAB contains a link or a special file.");

                        string name = Marshal.PtrToStringUni(entry.Name) ??
                            throw new InvalidDataException("The CAB contains an invalid file name.");
                        string target = targets.Add(name, isDirectory: false, entry.FileSize);

                        // SetupAPI writes to this path itself. Stage separately and move without overwriting.
                        string temporary = Path.Combine(targets.Root, ".cab-" + Guid.NewGuid().ToString("N") + ".tmp");
                        if (temporary.Length >= MaximumPathLength)
                            throw new InvalidDataException("The CAB extraction path is too long.");
                        pending = (temporary, target, entry.FileSize);
                        char[] pathBuffer = (temporary + '\0').ToCharArray();
                        Marshal.Copy(pathBuffer, 0, IntPtr.Add(parameter, CabinetTargetOffset), pathBuffer.Length);
                        return PerformFileOperation;
                    case FileExtractedNotification:
                        var result = Marshal.PtrToStructure<CabinetFilePaths>(parameter);
                        if (result.Error != 0)
                            throw new Win32Exception((int)result.Error, "Windows could not extract a CAB entry.");
                        if (pending is not { } file ||
                            !string.Equals(Marshal.PtrToStringUni(result.Target), file.Temporary, StringComparison.OrdinalIgnoreCase) ||
                            new FileInfo(file.Temporary).Length != file.Length ||
                            (File.GetAttributes(file.Temporary) & FileAttributes.ReparsePoint) != 0)
                            throw new InvalidDataException("The extracted CAB entry did not match its header.");

                        File.SetAttributes(file.Temporary, FileAttributes.Normal);
                        Directory.CreateDirectory(Path.GetDirectoryName(file.Destination)!);
                        File.Move(file.Temporary, file.Destination);
                        pending = null;
                        extractedCount++;
                        processed += file.Length;
                        if (reporting.ElapsedMilliseconds >= 125)
                        {
                            progress?.Report(new PackageProgress(PackageProgressStage.Extracting, processed, null));
                            reporting.Restart();
                        }
                        return 0;
                    default:
                        return 0;
                }
            }
            catch (Exception exception)
            {
                callbackError = ExceptionDispatchInfo.Capture(exception);
                return notification == FileInCabinetNotification ? AbortFileOperation : InvalidCabinetError;
            }
        };

        progress?.Report(new PackageProgress(PackageProgressStage.Extracting, 0, null));
        try
        {
            bool succeeded = SetupIterateCabinet(path, 0, callback, IntPtr.Zero);
            int error = Marshal.GetLastPInvokeError();
            callbackError?.Throw();
            cancellationToken.ThrowIfCancellationRequested();
            if (!succeeded)
                throw new Win32Exception(error, "Windows could not extract the CAB archive.");
            if (pending.HasValue || extractedCount != count)
                throw new InvalidDataException("The CAB file count does not match its header.");
        }
        finally
        {
            if (pending is { } file && File.Exists(file.Temporary))
            {
                File.SetAttributes(file.Temporary, FileAttributes.Normal);
                File.Delete(file.Temporary);
            }
        }

        progress?.Report(new PackageProgress(PackageProgressStage.Extracting, processed, processed));
    }

    private sealed class ExtractionTargets(string root)
    {
        private readonly Dictionary<string, bool> _directories = new(StringComparer.OrdinalIgnoreCase);
        private readonly HashSet<string> _entries = new(StringComparer.OrdinalIgnoreCase);
        private long _total;
        public string Root { get; } = root;

        public string Add(string name, bool isDirectory, long length)
        {
            if (name.Length is 0 or >= MaximumPathLength ||
                length is < 0 or > MaximumPackageSize || length > MaximumExtractedSize - _total)
                throw new InvalidDataException("An archive entry exceeds the allowed path or extraction size.");

            string path = Root;
            string[] components = name.Split(['/', '\\']);
            for (int index = 0; index < components.Length; index++)
            {
                string component = components[index];
                if (!IsValidComponent(component))
                    throw new InvalidDataException("The archive contains an unsafe Windows file name.");

                path = Path.Combine(path, component);
                bool needsDirectory = isDirectory || index < components.Length - 1;
                if (_directories.TryAdd(path, needsDirectory))
                {
                    if (_directories.Count > MaximumPaths)
                        throw new InvalidDataException("The archive would create too many files and directories.");
                }
                else if (_directories[path] != needsDirectory)
                {
                    throw new InvalidDataException("The archive contains conflicting file and directory paths.");
                }
            }

            if (path.Length >= MaximumPathLength || !_entries.Add(path))
                throw new InvalidDataException("The archive contains a long or duplicate path.");

            _total += length;
            return path;
        }

        private static bool IsValidComponent(string component)
        {
            if (component.Length is 0 or > MaximumComponentLength ||
                component[^1] is ' ' or '.' || component.Any(char.IsControl) ||
                component.AsSpan().ContainsAny(InvalidNameCharacters))
                return false;

            int dot = component.IndexOf('.');
            string stem = dot >= 0 ? component[..dot].TrimEnd(' ') : component;
            return !ReservedNames.Contains(stem);
        }
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct CabinetFileInfo
    {
        public IntPtr Name;
        public uint FileSize;
        public uint Error;
        public ushort DosDate;
        public ushort DosTime;
        public ushort DosAttributes;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = MaximumPathLength)]
        public string FullTargetName;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct CabinetFilePaths
    {
        public IntPtr Target;
        public IntPtr Source;
        public uint Error;
        public uint Flags;
    }

    [UnmanagedFunctionPointer(CallingConvention.Winapi)]
    private delegate uint CabinetCallback(IntPtr context, uint notification, IntPtr parameter1, IntPtr parameter2);

    [DllImport("setupapi.dll", EntryPoint = "SetupIterateCabinetW", ExactSpelling = true, CharSet = CharSet.Unicode,
        SetLastError = true)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetupIterateCabinet(string cabinet, uint reserved, CabinetCallback callback, IntPtr context);
}
