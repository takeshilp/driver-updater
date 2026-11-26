using System.Globalization;
using System.Runtime.InteropServices;
using System.ComponentModel;
using System.Diagnostics;
using System.Windows;
using System.Windows.Automation.Peers;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Media;
using DriverUpdater.Inventory;
using Microsoft.Win32;

namespace DriverUpdater.App;

public partial class MainWindow : Window
{
    private static readonly CultureInfo Russian = CultureInfo.GetCultureInfo("ru-RU");
    private readonly WindowsInventory _inventory = new();
    private InventorySnapshot? _snapshot;
    private DeviceRow[] _rows = [];
    private CancellationTokenSource? _activeOperation;
    private bool _closed;

    public MainWindow()
    {
        InitializeComponent();
    }

    protected override void OnSourceInitialized(EventArgs e)
    {
        base.OnSourceInitialized(e);

        if (OperatingSystem.IsWindowsVersionAtLeast(10, 0, 19041))
        {
            const int useImmersiveDarkMode = 20;
            int enabled = 1;
            _ = DwmSetWindowAttribute(new WindowInteropHelper(this).Handle, useImmersiveDarkMode, ref enabled, sizeof(int));
        }
    }

    protected override void OnClosed(EventArgs e)
    {
        _closed = true;
        _activeOperation?.Cancel();
        UpdatesPage.Cancel();
        PackagesPage.Cancel();
        base.OnClosed(e);
    }

    private async void OnLoaded(object sender, RoutedEventArgs e)
    {
        Loaded -= OnLoaded;
        await ScanAsync();
    }

    private async void OnScanClick(object sender, RoutedEventArgs e) => await ScanAsync();

    private async void OnExportClick(object sender, RoutedEventArgs e) => await ExportAsync();

    private async void OnPreviewKeyDown(object sender, KeyEventArgs e)
    {
        switch (e.Key, Keyboard.Modifiers)
        {
            case (Key.F, ModifierKeys.Control):
                e.Handled = true;
                DevicesPage.IsSelected = true;
                FilterBox.Focus();
                FilterBox.SelectAll();
                break;
            case (Key.F5, ModifierKeys.None):
                e.Handled = true;
                await ScanAsync();
                break;
            case (Key.S, ModifierKeys.Control | ModifierKeys.Shift):
                e.Handled = true;
                await ExportAsync();
                break;
        }
    }

    private async Task ScanAsync()
    {
        if (_activeOperation is not null)
            return;

        using var operation = new CancellationTokenSource();
        _activeOperation = operation;
        RefreshActions();
        SetStatus("Сканирование устройств…", "AccentBrush");

        if (_snapshot is null)
        {
            EmptyList.Text = "Чтение списка устройств Windows…";
            UpdatesPage.SetInventoryPending();
            PackagesPage.SetInventoryPending();
        }

        try
        {
            InventorySnapshot snapshot = await Task.Run(() => _inventory.Scan(operation.Token), operation.Token);
            if (_closed)
                return;

            ShowSnapshot(snapshot);
            SetStatus("Сканирование завершено", "AccentBrush");
        }
        catch (OperationCanceledException) when (operation.IsCancellationRequested)
        {
        }
        catch (Exception)
        {
            if (_closed)
                return;

            if (_snapshot is null)
            {
                ComputerModel.Text = "Модель неизвестна";
                ComputerSystem.Text = "Версия неизвестна";
                EmptyList.Text = "Не удалось получить список устройств";
                UpdatesPage.SetInventoryUnavailable();
                PackagesPage.SetInventoryUnavailable();
                SetStatus("Не удалось завершить сканирование. Нажмите F5, чтобы попробовать ещё раз.", "ErrorBrush");
            }
            else
            {
                SetStatus("Не удалось завершить сканирование. Показаны результаты предыдущего сканирования.", "ErrorBrush");
            }
        }
        finally
        {
            _activeOperation = null;
            if (!_closed)
                RefreshActions();
        }
    }

    private async Task ExportAsync()
    {
        if (_activeOperation is not null || _snapshot is not { } snapshot)
            return;

        var dialog = new SaveFileDialog
        {
            Title = "Экспорт отчёта инвентаризации",
            Filter = "Отчёт JSON (*.json)|*.json",
            DefaultExt = ".json",
            FileName = $"driver-inventory-{snapshot.CapturedAt.ToLocalTime():yyyy-MM-dd_HH-mm}.json",
            AddToRecent = false,
            AddExtension = true
        };

        if (dialog.ShowDialog(this) != true)
            return;

        using var operation = new CancellationTokenSource();
        _activeOperation = operation;
        RefreshActions();
        SetStatus("Сохранение отчёта…", "AccentBrush");

        try
        {
            await InventoryReport.SaveAsync(snapshot, dialog.FileName, operation.Token);
            if (!_closed)
                SetStatus($"Отчёт сохранён • {System.IO.Path.GetFileName(dialog.FileName)}", "AccentBrush");
        }
        catch (OperationCanceledException) when (operation.IsCancellationRequested)
        {
        }
        catch (Exception)
        {
            if (_closed)
                return;

            if (!_closed)
                SetStatus("Не удалось сохранить отчёт. Проверьте доступ к выбранной папке.", "ErrorBrush");
        }
        finally
        {
            _activeOperation = null;
            if (!_closed)
                RefreshActions();
        }
    }

    private void ShowSnapshot(InventorySnapshot snapshot)
    {
        _snapshot = snapshot;
        UpdatesPage.SetInventorySnapshot(snapshot);
        PackagesPage.SetInventorySnapshot(snapshot);
        _rows = snapshot.Devices
            .OrderByDescending(device => device.IsPresent)
            .ThenBy(device => device.Name, StringComparer.Create(Russian, ignoreCase: true))
            .ThenBy(device => device.InstanceId, StringComparer.OrdinalIgnoreCase)
            .Select(device => new DeviceRow(device))
            .ToArray();

        ComputerProfile computer = snapshot.Computer;
        ComputerModel.Text = Display(JoinParts(" ", computer.Manufacturer, computer.Model, computer.SystemSku));
        ComputerSystem.Text = Display(JoinParts(" • ", computer.WindowsVersion, computer.Architecture));
        ScanTime.Text = $"Сканирование {snapshot.CapturedAt.ToLocalTime().ToString("dd.MM.yyyy, HH:mm", Russian)}";
        RefreshDeviceList();
    }

    private void OnFilterTextChanged(object sender, TextChangedEventArgs e) => RefreshDeviceList();

    private void OnFilterChanged(object sender, RoutedEventArgs e) => RefreshDeviceList();

    private void RefreshDeviceList()
    {
        if (_snapshot is null)
            return;

        string query = FilterBox.Text.Trim();
        bool problemsOnly = ProblemFilter.IsChecked == true;
        string? selectedId = (DeviceList.SelectedItem as DeviceRow)?.Device.InstanceId;
        DeviceRow[] filtered = _rows
            .Where(row => (!problemsOnly || row.HasProblem) && row.Matches(query))
            .ToArray();

        DeviceList.ItemsSource = filtered;
        if (selectedId is not null)
        {
            DeviceList.SelectedItem = filtered.FirstOrDefault(row =>
                string.Equals(row.Device.InstanceId, selectedId, StringComparison.OrdinalIgnoreCase));
            if (DeviceList.SelectedItem is { } selected)
                DeviceList.ScrollIntoView(selected);
        }

        DeviceCount.Text = filtered.Length == _rows.Length
            ? filtered.Length.ToString("N0", Russian)
            : $"{filtered.Length.ToString("N0", Russian)} из {_rows.Length.ToString("N0", Russian)}";
        EmptyList.Text = _rows.Length == 0 ? "Список устройств пуст" : "Ничего не найдено по выбранным условиям";
        EmptyList.Visibility = filtered.Length == 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    private void OnDeviceSelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        var selected = DeviceList.SelectedItem as DeviceRow;
        DetailScroll.Visibility = selected is null ? Visibility.Collapsed : Visibility.Visible;
        DetailEmpty.Visibility = selected is null ? Visibility.Visible : Visibility.Collapsed;

        if (selected is null)
        {
            DetailSections.ItemsSource = null;
            return;
        }

        DeviceSnapshot device = selected.Device;
        DetailTitle.Text = device.Name;
        string? hardwareId = GetCatalogHardwareId(device);
        CatalogButton.Visibility = hardwareId is null ? Visibility.Collapsed : Visibility.Visible;
        CatalogButton.ToolTip = hardwareId is null ? null : $"Поиск в браузере по ИД оборудования • {hardwareId}";
        DetailSections.ItemsSource = new DetailSection[]
        {
            new("Драйвер",
            [
                new("Поставщик", Display(device.DriverProvider)),
                new("Версия", Display(device.DriverVersion)),
                new("Дата", device.DriverDate?.ToString("dd.MM.yyyy", Russian) ?? "—"),
                new("Файл INF", Display(device.DriverInfPath))
            ]),
            new("Устройство",
            [
                new("Состояние", selected.Status ?? (device.ProblemCode == 0 ? "Подключено" : "Подключено, код состояния недоступен")),
                new("Производитель", Display(device.Manufacturer)),
                new("Класс", Display(device.ClassName)),
                new("Служба", Display(device.Service)),
                new("GUID класса", device.ClassGuid == Guid.Empty ? "—" : device.ClassGuid.ToString("B"))
            ]),
            new("Идентификаторы",
            [
                new("Экземпляр устройства", device.InstanceId),
                new("Родительский экземпляр", Display(device.ParentInstanceId)),
                new("ИД оборудования", Display(string.Join(Environment.NewLine, device.HardwareIds))),
                new("Совместимые ИД", Display(string.Join(Environment.NewLine, device.CompatibleIds)))
            ])
        };
        DetailScroll.ScrollToTop();
    }

    private void OnCatalogClick(object sender, RoutedEventArgs e)
    {
        if (DeviceList.SelectedItem is not DeviceRow selected || GetCatalogHardwareId(selected.Device) is not { } hardwareId)
            return;

        var uri = new Uri("https://www.catalog.update.microsoft.com/Search.aspx?q=" + Uri.EscapeDataString(hardwareId));
        try
        {
            Process.Start(new ProcessStartInfo(uri.AbsoluteUri) { UseShellExecute = true });
        }
        catch (Win32Exception)
        {
            SetStatus("Не удалось открыть каталог Microsoft. Проверьте браузер по умолчанию.", "ErrorBrush");
        }
    }

    private static string? GetCatalogHardwareId(DeviceSnapshot device) =>
        device.HardwareIds.FirstOrDefault(id => !string.IsNullOrWhiteSpace(id));

    private void RefreshActions()
    {
        ScanButton.IsEnabled = _activeOperation is null;
        ExportButton.IsEnabled = _activeOperation is null && _snapshot is not null;
    }

    private void SetStatus(string message, string brushKey)
    {
        StatusMessage.Text = message;
        StatusMessage.Foreground = (Brush)FindResource(brushKey);
        UIElementAutomationPeer.CreatePeerForElement(StatusMessage)?.RaiseAutomationEvent(AutomationEvents.LiveRegionChanged);
    }

    private static string Display(string? value) => string.IsNullOrWhiteSpace(value) ? "—" : value;

    private static string JoinParts(string separator, params string?[] values) =>
        string.Join(separator, values.Where(value => !string.IsNullOrWhiteSpace(value)).Distinct(StringComparer.OrdinalIgnoreCase));

    [DllImport("dwmapi.dll", ExactSpelling = true)]
    private static extern int DwmSetWindowAttribute(nint window, int attribute, ref int value, int valueSize);

    private sealed class DeviceRow(DeviceSnapshot device)
    {
        public DeviceSnapshot Device { get; } = device;

        public bool HasProblem => Device.IsPresent && Device.ProblemCode is > 0;

        public string? Status => !Device.IsPresent ? "Не подключено" : Device.ProblemCode switch
        {
            22 => "Отключено",
            28 => "Драйвер отсутствует",
            > 0 => $"Код {Device.ProblemCode}",
            _ => null
        };

        public string Subtitle => JoinParts(" • ", Device.ClassName, Device.DriverVersion);

        public string AccessibleName => JoinParts(", ", Device.Name, Device.ClassName, Device.DriverVersion, Status);

        public string Icon => Device.ClassName.ToUpperInvariant() switch
        {
            "DISPLAY" or "MONITOR" => "\uE7F4",
            "NET" => "\uE968",
            "MEDIA" or "AUDIOENDPOINT" => "\uE8D6",
            "DISKDRIVE" or "VOLUME" => "\uEDA2",
            "KEYBOARD" => "\uE765",
            "MOUSE" => "\uE962",
            "BLUETOOTH" => "\uE702",
            "USB" or "USBDEVICE" => "\uE88E",
            _ => "\uE950"
        };

        public bool Matches(string query)
        {
            if (query.Length == 0)
                return true;

            bool Contains(string? value) => value?.Contains(query, StringComparison.OrdinalIgnoreCase) == true;

            return Contains(Device.Name) ||
                   Contains(Device.ClassName) ||
                   Contains(Device.Manufacturer) ||
                   Contains(Device.DriverProvider) ||
                   Contains(Device.DriverVersion) ||
                   Contains(Device.DriverInfPath) ||
                   Contains(Device.InstanceId) ||
                   Device.HardwareIds.Any(Contains) ||
                   Device.CompatibleIds.Any(Contains);
        }
    }

    private sealed record DetailSection(string Heading, IReadOnlyList<DetailField> Fields);
}

internal sealed record DetailField(string Label, string Value);
