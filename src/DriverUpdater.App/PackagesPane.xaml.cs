using System.Globalization;
using System.IO;
using System.Net.Http;
using System.Windows;
using System.Windows.Automation.Peers;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using DriverUpdater.Inventory;
using DriverUpdater.Packages;
using Microsoft.Win32;

namespace DriverUpdater.App;

public partial class PackagesPane : UserControl
{
    private static readonly CultureInfo Russian = CultureInfo.GetCultureInfo("ru-RU");
    private readonly PackagePreparation _preparation = new();
    private InventorySnapshot? _snapshot;
    private CancellationTokenSource? _operation;
    private PackageProgressStage? _stage;

    public PackagesPane()
    {
        InitializeComponent();
    }

    internal void SetInventorySnapshot(InventorySnapshot snapshot)
    {
        bool hadSnapshot = _snapshot is not null;
        _snapshot = snapshot;
        _operation?.Cancel();
        ShowResult(null);
        SetState(hadSnapshot
            ? "Список устройств обновлён. Пакет можно проверить повторно."
            : "Выберите файл пакета или вставьте прямую HTTPS-ссылку.");
        RefreshActions();
    }

    internal void SetInventoryPending() => SetState("Ожидание списка устройств…");

    internal void SetInventoryUnavailable() =>
        SetState("Список устройств недоступен. Повторите сканирование (F5).", "ErrorBrush");

    internal void Cancel()
    {
        _snapshot = null;
        _operation?.Cancel();
    }

    private async void OnOpenPackageClick(object sender, RoutedEventArgs e)
    {
        if (_operation is not null || _snapshot is null)
            return;

        var dialog = new OpenFileDialog
        {
            Title = "Выберите пакет драйвера",
            Filter = "Пакеты драйверов (*.inf;*.zip;*.cab)|*.inf;*.zip;*.cab|INF (*.inf)|*.inf|ZIP (*.zip)|*.zip|CAB (*.cab)|*.cab",
            CheckFileExists = true,
            Multiselect = false,
            AddToRecent = false
        };

        if (dialog.ShowDialog(Window.GetWindow(this)) != true)
            return;

        string path = dialog.FileName;
        if (Path.GetExtension(path).ToLowerInvariant() is not (".inf" or ".zip" or ".cab"))
        {
            SetState("Выберите файл с расширением .inf, .zip или .cab.", "ErrorBrush");
            return;
        }

        await PrepareAsync((directory, snapshot, progress, token) =>
            _preparation.InspectLocalAsync(path, directory, snapshot, progress, token));
    }

    private async void OnDownloadPackageClick(object sender, RoutedEventArgs e) => await DownloadAsync();

    private async void OnAddressKeyDown(object sender, KeyEventArgs e)
    {
        if (e.Key != Key.Enter || !DownloadPackageButton.IsEnabled)
            return;

        e.Handled = true;
        await DownloadAsync();
    }

    private async Task DownloadAsync()
    {
        if (_operation is not null || _snapshot is null)
            return;

        if (!Uri.TryCreate(AddressBox.Text.Trim(), UriKind.Absolute, out Uri? uri) ||
            !PackageDownloader.IsSupportedUri(uri))
        {
            SetState("Укажите прямую HTTPS-ссылку на пакет из разрешённого источника.", "ErrorBrush");
            AddressBox.Focus();
            return;
        }

        await PrepareAsync((directory, snapshot, progress, token) =>
            _preparation.DownloadAndInspectAsync(uri, directory, snapshot, progress, token));
    }

    private async Task PrepareAsync(
        Func<string, InventorySnapshot, IProgress<PackageProgress>, CancellationToken, Task<PackageInspectionResult>> prepare)
    {
        if (_operation is not null || _snapshot is not { } snapshot)
            return;

        using var operation = new CancellationTokenSource();
        _operation = operation;
        _stage = null;
        ShowResult(null);
        PreparationProgress.Value = 0;
        PreparationProgress.IsIndeterminate = true;
        SetState("Подготовка пакета…", "AccentBrush");
        RefreshActions();

        if (IsVisible && Window.GetWindow(this)?.IsActive == true)
            CancelPreparationButton.Focus();

        var progress = new Progress<PackageProgress>(update =>
        {
            if (ReferenceEquals(_operation, operation) && ReferenceEquals(_snapshot, snapshot) && !operation.IsCancellationRequested)
                ShowProgress(update);
        });

        try
        {
            string? directory = Environment.GetEnvironmentVariable("DRIVERUPDATER_WORKDIR");
            if (string.IsNullOrWhiteSpace(directory))
                directory = Path.Combine(AppContext.BaseDirectory, ".data", "packages");

            PackageInspectionResult result = await Task.Run(
                () => prepare(directory, snapshot, progress, operation.Token), operation.Token);
            operation.Token.ThrowIfCancellationRequested();
            if (!ReferenceEquals(_snapshot, snapshot))
                return;

            ShowResult(result);
            if (result.Drivers.Count == 0)
                SetState("Проверка завершена. В пакете не найдено файлов INF.", "WarningBrush");
            else if (result.Drivers.Any(driver => !driver.FilesVerified || driver.Issues.Count > 0))
                SetState("Проверка завершена. Откройте отчёт по INF, чтобы просмотреть замечания.", "WarningBrush");
            else
                SetState("Проверка файлов пакета завершена. Совпадения показаны в отчёте.", "AccentBrush");
        }
        catch (OperationCanceledException) when (operation.IsCancellationRequested)
        {
            if (ReferenceEquals(_snapshot, snapshot))
                SetState("Подготовка пакета отменена.");
        }
        catch (Exception error)
        {
            if (ReferenceEquals(_snapshot, snapshot))
                SetState(DescribeFailure(error), "ErrorBrush");
        }
        finally
        {
            bool returnFocus = CancelPreparationButton.IsKeyboardFocused;
            _operation = null;
            PreparationProgress.IsIndeterminate = false;
            RefreshActions();

            if (returnFocus && IsVisible && _snapshot is not null)
            {
                if (InfList.Items.Count > 0)
                    InfList.Focus();
                else
                    OpenPackageButton.Focus();
            }
        }
    }

    private void OnCancelPreparationClick(object sender, RoutedEventArgs e)
    {
        if (_operation is not { IsCancellationRequested: false } operation)
            return;

        SetState("Отмена подготовки пакета…");
        CancelPreparationButton.IsEnabled = false;
        operation.Cancel();
    }

    private void RefreshActions()
    {
        bool busy = _operation is not null;
        bool canStart = _snapshot is not null && !busy;
        OpenPackageButton.IsEnabled = canStart;
        DownloadPackageButton.IsEnabled = canStart;
        AddressBox.IsReadOnly = busy;

        bool active = busy && _snapshot is not null;
        PreparationProgress.Visibility = active ? Visibility.Visible : Visibility.Collapsed;
        CancelPreparationButton.Visibility = active ? Visibility.Visible : Visibility.Collapsed;
        CancelPreparationButton.IsEnabled = _operation is { IsCancellationRequested: false };
    }

    private void ShowProgress(PackageProgress progress)
    {
        bool stageChanged = _stage != progress.Stage;
        _stage = progress.Stage;
        double? percent = progress.Total is long total && total > 0
            ? Math.Clamp(100d * progress.Processed / total, 0, 100)
            : null;
        PreparationProgress.IsIndeterminate = !percent.HasValue;
        PreparationProgress.Value = percent ?? 0;

        string caption = progress.Stage switch
        {
            PackageProgressStage.Downloading => "Загрузка пакета",
            PackageProgressStage.Extracting => "Распаковка архива",
            PackageProgressStage.Checking => "Проверка файлов пакета",
            _ => "Подготовка пакета"
        };

        string suffix = percent.HasValue
            ? $" • {percent.Value.ToString("N0", Russian)} %"
            : progress.Stage == PackageProgressStage.Downloading
                ? $" • {(progress.Processed / 1048576d).ToString("N1", Russian)} МиБ"
                : "…";
        SetState(caption + suffix, "AccentBrush", stageChanged);
    }

    private void SetState(string message, string brushKey = "MutedBrush", bool announce = true)
    {
        if (PackageState.Text == message)
            return;

        PackageState.Text = message;
        PackageState.Foreground = (Brush)FindResource(brushKey);
        if (announce)
            UIElementAutomationPeer.CreatePeerForElement(PackageState)?.RaiseAutomationEvent(AutomationEvents.LiveRegionChanged);
    }

    private void ShowResult(PackageInspectionResult? result)
    {
        InfList.ItemsSource = result?.Drivers.Select(driver => new InfRow(driver)).ToArray();
        int count = result?.Drivers.Count ?? 0;
        InfCount.Text = result is null ? string.Empty : count.ToString("N0", Russian);
        InfEmpty.Text = result is null ? "Здесь появятся INF из выбранного пакета." : "В пакете нет файлов INF.";
        InfEmpty.Visibility = count > 0 ? Visibility.Collapsed : Visibility.Visible;

        ReportEmpty.Visibility = result is null ? Visibility.Visible : Visibility.Collapsed;
        ReportScroll.Visibility = result is null ? Visibility.Collapsed : Visibility.Visible;
        PackageHeading.Visibility = count > 0 ? Visibility.Visible : Visibility.Collapsed;
        PackageFields.ItemsSource = result is null ? null : new DetailField[]
        {
            new("Имя", result.Name),
            new("SHA‑256", result.Sha256)
        };

        if (count > 0)
            InfList.SelectedIndex = 0;
        else
        {
            ReportTitle.Text = result?.Name ?? string.Empty;
            ShowInf(null);
            ReportScroll.ScrollToTop();
        }
    }

    private void OnInfSelected(object sender, SelectionChangedEventArgs e)
    {
        ShowInf((InfList.SelectedItem as InfRow)?.Driver);
        ReportScroll.ScrollToTop();
    }

    private void ShowInf(PackageDriverInspection? driver)
    {
        IssuesHeading.Visibility = driver?.Issues.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        MatchesHeading.Visibility = driver is null ? Visibility.Collapsed : Visibility.Visible;
        NoInfMatches.Visibility = Visibility.Collapsed;

        if (driver is null)
        {
            InfFields.ItemsSource = null;
            InfIssues.ItemsSource = null;
            InfMatches.ItemsSource = null;
            return;
        }

        ReportTitle.Text = driver.InfPath;
        InfFields.ItemsSource = new DetailField[]
        {
            new("Каталог CAT", string.IsNullOrWhiteSpace(driver.CatalogName) ? "Не указан" : driver.CatalogName),
            new("Сверено файлов с каталогом", FileCounts(driver)),
            new("Проверка содержимого", driver.FilesVerified
                ? "Содержимое всех проверяемых файлов подтверждено каталогом."
                : "Содержимое пакета подтверждено не полностью.")
        };
        InfIssues.ItemsSource = driver.Issues.Select(DescribeIssue).ToArray();

        var groups = driver.Candidates.SelectMany(candidate => candidate.Matches)
            .GroupBy(match => match.InstanceId, StringComparer.OrdinalIgnoreCase)
            .Select(group =>
            {
                string[] reasons = group.Select(match =>
                {
                    string reason = UpdatesPane.MatchReason(match.Kind);
                    return string.IsNullOrWhiteSpace(match.HardwareIdentifier)
                        ? reason
                        : $"{reason} • {match.HardwareIdentifier}";
                }).Distinct().ToArray();
                string details = string.Join(Environment.NewLine, reasons.Append(group.Key));
                return new DetailField(group.First().DeviceName, details);
            })
            .ToArray();

        InfMatches.ItemsSource = groups;
        if (groups.Length == 0)
        {
            NoInfMatches.Visibility = Visibility.Visible;
            NoInfMatches.Text = driver.Issues.Any(issue => issue.Code is PackageIssueCode.InvalidInf or PackageIssueCode.DeviceMatchUnavailable)
                ? "Сопоставить INF со списком устройств не удалось."
                : "Совпадений с устройствами не найдено.";
        }
    }

    private static DetailField DescribeIssue(PackageIssue issue)
    {
        string caption = issue.Code switch
        {
            PackageIssueCode.InvalidInf => "Ошибка чтения INF",
            PackageIssueCode.Firmware => "Пакет прошивки",
            PackageIssueCode.MissingCatalog => "Каталог CAT отсутствует",
            PackageIssueCode.CatalogUntrusted => "Подпись каталога не подтверждена",
            PackageIssueCode.MissingFile => "Файл из INF отсутствует в пакете",
            PackageIssueCode.NotInCatalog => "Файл не подтверждён каталогом",
            PackageIssueCode.UnsupportedLayout => "Структура пакета не поддерживается для полной проверки",
            PackageIssueCode.DeviceMatchUnavailable => "Сопоставление с устройствами недоступно",
            _ => "Ошибка проверки пакета"
        };
        var details = new List<string>();
        if (!string.IsNullOrWhiteSpace(issue.Item))
            details.Add(issue.Item);
        if (issue.NativeCode is int code)
            details.Add($"Код Windows 0x{unchecked((uint)code):X8}");

        return new DetailField(caption, details.Count > 0 ? string.Join(Environment.NewLine, details) : "—");
    }

    private static string DescribeFailure(Exception error) => error switch
    {
        FileNotFoundException => "Файл пакета недоступен. Проверьте расположение файла и повторите попытку.",
        UnauthorizedAccessException => "Не удалось прочитать пакет или записать рабочие файлы. Проверьте права доступа.",
        HttpRequestException or TimeoutException => "Не удалось скачать пакет. Проверьте адрес и подключение.",
        InvalidDataException => "Не удалось прочитать пакет. Проверьте, что файл целый и его формат поддерживается.",
        NotSupportedException or ArgumentException => "Формат пакета или адрес загрузки не поддерживается.",
        _ => "Не удалось подготовить пакет. Проверьте источник и повторите попытку."
    };

    private static string FileCounts(PackageDriverInspection driver) =>
        $"{driver.VerifiedFiles.ToString("N0", Russian)} из {driver.FileCount.ToString("N0", Russian)}";

    private sealed class InfRow(PackageDriverInspection driver)
    {
        public PackageDriverInspection Driver { get; } = driver;
        public string InfPath => Driver.InfPath;
        public string Summary => Driver.Issues.Count > 0
            ? $"Сверено {FileCounts(Driver)} • замечаний {Driver.Issues.Count.ToString("N0", Russian)}"
            : $"Сверено {FileCounts(Driver)}";
        public string AccessibleName => $"{InfPath}, {Summary}";
    }
}
