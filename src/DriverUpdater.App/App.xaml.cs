using System.Windows;

using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Net.Http;
using System.Security.Cryptography;
using System.Text.Json;
using System.Windows.Controls;

namespace DriverUpdater.App;

public partial class App : Application
{
    protected override async void OnStartup(StartupEventArgs e)
    {
        base.OnStartup(e);

        PortableInstallation? installation = null;
        try
        {
            installation = PortableInstallation.Detect();
            if (installation is not null && await installation.TryForwardAsync(e.Args, CancellationToken.None))
            {
                Shutdown();
                return;
            }
        }
        catch (Exception error) when (IsUpdateFailure(error))
        {
            Trace.TraceWarning(error.ToString());
        }

        var window = new MainWindow();
        MainWindow = window;
        if (installation is not null)
            window.ContentRendered += OnContentRendered;
        window.Show();

        async void OnContentRendered(object? sender, EventArgs args)
        {
            window.ContentRendered -= OnContentRendered;
            await CheckForUpdateAsync(window, installation!, e.Args);
        }
    }

    private async Task CheckForUpdateAsync(Window owner, PortableInstallation installation, string[] arguments)
    {
        using var cancellation = new CancellationTokenSource();
        owner.Closed += OnOwnerClosed;
        try
        {
            installation.SignalReady();
            var client = new PortableReleaseClient();
            PortableRelease? release = await client.FindUpdateAsync(installation.CurrentVersion, cancellation.Token);
            if (release is null || cancellation.IsCancellationRequested)
                return;

            if (MessageBox.Show(owner, $"Доступна версия {release.Version}. Скачать обновление и перезапустить приложение?",
                "Обновление приложения", MessageBoxButton.YesNo, MessageBoxImage.Question, MessageBoxResult.No) !=
                MessageBoxResult.Yes)
                return;

            if (ShowInstallDialog(owner, client, installation, release, arguments, cancellation.Token))
                Shutdown();
        }
        catch (Exception error) when (IsUpdateFailure(error))
        {
            Trace.TraceWarning(error.ToString());
        }
        finally
        {
            owner.Closed -= OnOwnerClosed;
        }

        void OnOwnerClosed(object? sender, EventArgs args) => cancellation.Cancel();
    }

    private static bool ShowInstallDialog(Window owner, PortableReleaseClient client, PortableInstallation installation,
        PortableRelease release, string[] arguments, CancellationToken ownerToken)
    {
        using var cancellation = CancellationTokenSource.CreateLinkedTokenSource(ownerToken);
        var button = new Button
        {
            Content = "Отмена",
            HorizontalAlignment = HorizontalAlignment.Right,
            MinWidth = 90,
            Padding = new Thickness(12, 4, 12, 4)
        };
        var panel = new StackPanel { Margin = new Thickness(20) };
        panel.Children.Add(new TextBlock { Text = $"Загрузка и проверка версии {release.Version}…" });
        panel.Children.Add(new ProgressBar { IsIndeterminate = true, Height = 8, Margin = new Thickness(0, 14, 0, 14) });
        panel.Children.Add(button);
        var dialog = new Window
        {
            Owner = owner,
            Title = "Обновление приложения",
            WindowStartupLocation = WindowStartupLocation.CenterOwner,
            ResizeMode = ResizeMode.NoResize,
            ShowInTaskbar = false,
            Width = 370,
            SizeToContent = SizeToContent.Height,
            Content = panel
        };

        bool finished = false;
        bool applied = false;
        bool failed = false;
        button.Click += (_, _) => dialog.Close();
        dialog.Closing += (_, e) =>
        {
            if (finished)
                return;
            e.Cancel = true;
            button.IsEnabled = false;
            cancellation.Cancel();
        };
        dialog.ContentRendered += OnContentRendered;
        dialog.ShowDialog();
        if (failed && !ownerToken.IsCancellationRequested)
            MessageBox.Show(owner, "Не удалось установить обновление. Можно продолжить работу в текущей версии.",
                "Обновление приложения", MessageBoxButton.OK, MessageBoxImage.Warning);
        return applied;

        async void OnContentRendered(object? sender, EventArgs e)
        {
            dialog.ContentRendered -= OnContentRendered;
            try
            {
                await installation.ApplyAsync(client, release, arguments, cancellation.Token);
                applied = true;
            }
            catch (Exception error) when (IsUpdateFailure(error))
            {
                Trace.TraceWarning(error.ToString());
                failed = !cancellation.IsCancellationRequested;
            }
            finally
            {
                finished = true;
                if (dialog.IsVisible)
                    dialog.Close();
            }
        }
    }

    private static bool IsUpdateFailure(Exception error) => error is IOException or HttpRequestException or
        InvalidDataException or UnauthorizedAccessException or CryptographicException or JsonException or
        OperationCanceledException or KeyNotFoundException or InvalidOperationException or FormatException or Win32Exception;
}
