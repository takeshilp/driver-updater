using System.Globalization;
using System.IO;
using System.Windows;
using System.Windows.Automation.Peers;
using System.Windows.Controls;
using System.Windows.Media;
using DriverUpdater.Inventory;
using DriverUpdater.Updates;
using Microsoft.Win32;

namespace DriverUpdater.App;

public partial class UpdatesPane : UserControl
{
    private static readonly CultureInfo Russian = CultureInfo.GetCultureInfo("ru-RU");
    private readonly WindowsUpdateSearch _windowsUpdate = new();
    private readonly LocalInfInspection _localInf = new();
    private InventorySnapshot? _snapshot;
    private CancellationTokenSource? _operation;
    private bool _hasPresentDevices;

    public UpdatesPane()
    {
        InitializeComponent();
    }

    internal void SetInventorySnapshot(InventorySnapshot snapshot)
    {
        bool hadSnapshot = _snapshot is not null;
        _snapshot = snapshot;
        _hasPresentDevices = snapshot.Devices.Any(device => device.IsPresent);
        _operation?.Cancel();
        SetCandidates([]);

        if (!_hasPresentDevices)
            SetState("В списке нет подключённых устройств для сопоставления.");
        else if (hadSnapshot)
            SetState("Список устройств обновлён. Запустите новую проверку.");
        else
            SetState("Выберите Windows Update или файл INF.");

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

    private async void OnWindowsSearchClick(object sender, RoutedEventArgs e) =>
        await RunCheckAsync("Windows Update", async (snapshot, cancellationToken) =>
        {
            WindowsUpdateResult result = await _windowsUpdate.SearchAsync(snapshot, cancellationToken);
            return new CheckResult(result.Candidates, result.IsPartial);
        });

    private async void OnLocalInfClick(object sender, RoutedEventArgs e)
    {
        if (_operation is not null || !_hasPresentDevices)
            return;

        var dialog = new OpenFileDialog
        {
            Title = "Выберите файл драйвера INF",
            Filter = "Файл драйвера (*.inf)|*.inf",
            DefaultExt = ".inf",
            CheckFileExists = true,
            Multiselect = false,
            AddToRecent = false
        };

        if (dialog.ShowDialog(Window.GetWindow(this)) != true)
            return;

        string path = dialog.FileName;
        if (!string.Equals(Path.GetExtension(path), ".inf", StringComparison.OrdinalIgnoreCase))
        {
            SetCandidates([]);
            SetState("Выберите файл с расширением .inf.", "ErrorBrush");
            return;
        }

        await RunCheckAsync(Path.GetFileName(path), async (snapshot, cancellationToken) =>
        {
            IReadOnlyList<DriverCandidate> candidates = await Task.Run(
                () => _localInf.Inspect(path, snapshot, cancellationToken), cancellationToken);
            return new CheckResult(candidates, IsPartial: false);
        });
    }

    private async Task RunCheckAsync(
        string source, Func<InventorySnapshot, CancellationToken, Task<CheckResult>> runCheck)
    {
        if (_operation is not null || !_hasPresentDevices || _snapshot is not { } snapshot)
            return;

        using var operation = new CancellationTokenSource();
        _operation = operation;
        SetCandidates([]);
        SetState($"Идёт проверка • {source}", "AccentBrush");
        RefreshActions();
        if (IsVisible && Window.GetWindow(this)?.IsActive == true)
            CancelButton.Focus();

        try
        {
            CheckResult result = await runCheck(snapshot, operation.Token)
                .WaitAsync(TimeSpan.FromMinutes(3), operation.Token);
            if (!ReferenceEquals(_snapshot, snapshot))
                return;

            SetCandidates(result.Candidates);
            if (result.IsPartial)
                SetState($"{source} • получена только часть результатов.", "WarningBrush");
            else if (result.Candidates.Count == 0)
                SetState($"{source} • совпадений для текущего списка устройств не найдено.");
            else
                SetState($"{source} • проверка завершена.", "AccentBrush");
        }
        catch (OperationCanceledException) when (operation.IsCancellationRequested)
        {
            if (ReferenceEquals(_snapshot, snapshot))
                SetState($"{source} • проверка отменена.");
        }
        catch (TimeoutException)
        {
            operation.Cancel();
            if (ReferenceEquals(_snapshot, snapshot))
                SetState($"{source} • истекло время ожидания. Попробуйте ещё раз.", "WarningBrush");
        }
        catch (NotSupportedException)
        {
            if (ReferenceEquals(_snapshot, snapshot))
                SetState("Этот тип пакета не поддерживается. Для проверки доступны драйверы устройств.", "WarningBrush");
        }
        catch (Exception)
        {
            if (ReferenceEquals(_snapshot, snapshot))
                SetState($"{source} • не удалось завершить проверку. Попробуйте ещё раз.", "ErrorBrush");
        }
        finally
        {
            bool focusWasOnCancel = CancelButton.IsKeyboardFocused;
            _operation = null;
            RefreshActions();

            if (focusWasOnCancel && IsVisible)
            {
                if (CandidateList.Items.Count != 0)
                    CandidateList.Focus();
                else if (WindowsSearchButton.IsEnabled)
                    WindowsSearchButton.Focus();
            }
        }
    }

    private void OnCancelClick(object sender, RoutedEventArgs e) => _operation?.Cancel();

    private void RefreshActions()
    {
        bool busy = _operation is not null;
        bool canCheck = _hasPresentDevices && _snapshot is not null && !busy;
        WindowsSearchButton.IsEnabled = canCheck;
        LocalInfButton.IsEnabled = canCheck;
        CancelButton.Visibility = busy && _snapshot is not null ? Visibility.Visible : Visibility.Collapsed;
    }

    private void SetCandidates(IReadOnlyList<DriverCandidate> candidates)
    {
        CandidateList.ItemsSource = candidates.Select(candidate => new CandidateRow(candidate)).ToArray();
        CandidateCount.Text = candidates.Count > 0 ? candidates.Count.ToString("N0", Russian) : string.Empty;
        NoCandidateSelected.Text = candidates.Count > 0 ? "Выберите результат проверки" : "Появится после выбора драйвера";
    }

    private void SetState(string message, string brushKey = "MutedBrush")
    {
        SearchState.Text = message;
        SearchState.Foreground = (Brush)FindResource(brushKey);
        UIElementAutomationPeer.CreatePeerForElement(SearchState)?.RaiseAutomationEvent(AutomationEvents.LiveRegionChanged);
    }

    private void OnCandidateSelected(object sender, SelectionChangedEventArgs e)
    {
        var selected = CandidateList.SelectedItem as CandidateRow;
        CandidateDetails.Visibility = selected is null ? Visibility.Collapsed : Visibility.Visible;
        NoCandidateSelected.Visibility = selected is null ? Visibility.Visible : Visibility.Collapsed;

        if (selected is null)
        {
            CandidateMetadata.ItemsSource = null;
            CandidateMatches.ItemsSource = null;
            return;
        }

        DriverCandidate candidate = selected.Candidate;
        CandidateTitle.Text = selected.Title;
        var fields = new List<DetailField>
        {
            new("Источник", selected.Source),
            new("Поставщик", ValueOrUnknown(candidate.Provider)),
            new("Версия", ValueOrUnknown(candidate.Version)),
            new("Дата", candidate.Date?.ToString("dd.MM.yyyy", Russian) ?? "—"),
            new("Класс", ValueOrUnknown(candidate.DriverClass))
        };

        if (candidate.IsOptional is bool optional)
            fields.Add(new("Необязательное обновление", optional ? "Да" : "Нет"));

        CandidateMetadata.ItemsSource = fields;

        var groups = candidate.Matches
            .GroupBy(match => match.InstanceId, StringComparer.OrdinalIgnoreCase)
            .Select(group => new MatchGroup(
                group.First().DeviceName,
                group.Select(match => new DetailField(MatchReason(match.Kind), ValueOrUnknown(match.HardwareIdentifier)))
                    .Distinct()
                    .Append(new DetailField("Экземпляр устройства", group.Key))
                    .ToArray()))
            .ToArray();

        NoMatches.Visibility = groups.Length == 0 ? Visibility.Visible : Visibility.Collapsed;
        CandidateMatches.ItemsSource = groups;
        CandidateDetails.ScrollToTop();
    }

    internal static string MatchReason(DriverCandidateMatchKind kind) => kind switch
    {
        DriverCandidateMatchKind.HardwareId => "Точное совпадение по ИД оборудования",
        DriverCandidateMatchKind.CompatibleId => "Совпадение по совместимому ИД",
        DriverCandidateMatchKind.WindowsMatch => "Совместимость по списку Windows",
        _ => "Основание совпадения неизвестно"
    };

    private static string ValueOrUnknown(string? value) => string.IsNullOrWhiteSpace(value) ? "—" : value;

    private sealed record CheckResult(IReadOnlyList<DriverCandidate> Candidates, bool IsPartial);
    private sealed record MatchGroup(string DeviceName, IReadOnlyList<DetailField> Reasons);

    private sealed class CandidateRow(DriverCandidate candidate)
    {
        public DriverCandidate Candidate { get; } = candidate;
        public string Title => ValueOrUnknown(Candidate.Title);
        public string Source => Candidate.Source == DriverCandidateSource.WindowsUpdate ? "Windows Update" : "Файл INF";
        public string Subtitle => string.Join(" • ", new[] { Source, Candidate.Provider, Candidate.Version }
            .Where(part => !string.IsNullOrWhiteSpace(part)));
        public string AccessibleName => $"{Title}, {Subtitle}";
    }
}
