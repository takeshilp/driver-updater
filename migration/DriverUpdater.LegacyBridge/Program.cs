using System.ComponentModel;
using System.Diagnostics;

string executable = Path.Combine(AppContext.BaseDirectory, "driver-updater.exe");
try
{
    if ((File.GetAttributes(executable) & (FileAttributes.Directory | FileAttributes.ReparsePoint)) != 0)
        return 1;

    var start = new ProcessStartInfo(executable)
    {
        UseShellExecute = false,
        WorkingDirectory = AppContext.BaseDirectory
    };
    foreach (string argument in args)
        start.ArgumentList.Add(argument);

    using var job = RustChildJob.Create();
    using Process? child = Process.Start(start);
    if (child is null)
        return 1;

    if (!RustChildJob.TryAssign(job, child.SafeHandle))
    {
        if (child.HasExited)
            return child.ExitCode;

        child.Kill();
        child.WaitForExit();
        return 1;
    }

    // The old launcher monitors this process while its ready event is inherited by the Rust app.
    child.WaitForExit();
    return child.ExitCode;
}
catch (Exception error) when (error is IOException or UnauthorizedAccessException or Win32Exception or InvalidOperationException)
{
    return 1;
}
