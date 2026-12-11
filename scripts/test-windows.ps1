# Drives a test build of the Windows app from outside and checks what it did. It uses a
# folder of its own (BLANKR_TEST_DIR) and never installs a keyboard hook, but it does
# use the real clipboard and mouse, put windows in front of everything and switch Windows
# between light and dark (putting your choice back at the end), so run it on a build
# machine or a spare PC.
#
#   cargo build --features blankr-editor/test-hooks,blankr-panel/test-hooks
#   pwsh scripts/test-windows.ps1 -Binaries target\debug -Output test-results
#
# The screen is recorded to a Desktop folder of the test's own. Sound is made up by the
# test build; no microphone is used.
#
# buddi, the panel as a product of its own, is tested by the same script:
#
#   pwsh scripts/test-windows.ps1 -PanelOnly -PanelExecutable target\debug\buddi.exe `
#       -ProductId com.buddi.app -ProductName buddi -DataFolder buddi -Output test-results
param(
    # The folder holding blankr.exe and blankr-panel.exe.
    [string] $Binaries,
    [Parameter(Mandatory)] [string] $Output,
    # Leaves out everything about the editor.
    [switch] $PanelOnly,
    # The panel program, if it is not blankr-panel.exe in -Binaries.
    [string] $PanelExecutable,
    [string] $ProductId = "com.blankr.app",
    [string] $ProductName = "blankr.",
    # The product's folder under %APPDATA%, which a test copy must leave alone.
    [string] $DataFolder = "Blankr",
    # blankr-recorder's `record` example built with test-hooks; with it the pictures in
    # recordings are checked too.
    [string] $RecorderTool
)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Windows.Forms, System.Drawing

# A window of the test's own that appears without becoming the program in front. The panel
# closes when another program comes to the front (on purpose), so the plain colors the
# tests put behind it must not take the front themselves.
# PowerShell 7 compiles against exactly the assemblies it is given, so name every one the
# class touches by its file: Form lives in one, Component and CreateParams in others.
$runtimeFolder = Split-Path ([object].Assembly.Location)
$quietReferences = @(
    [System.Windows.Forms.Form], [System.ComponentModel.Component], [System.Windows.Forms.CreateParams],
    [System.ComponentModel.IComponent], [System.Drawing.Point], [object]
) | ForEach-Object { $_.Assembly.Location } | Sort-Object -Unique
$quietReferences += Get-ChildItem $runtimeFolder -Filter "System.Runtime.dll" | ForEach-Object FullName
$quietReferences += Get-ChildItem $runtimeFolder -Filter "netstandard.dll" | ForEach-Object FullName
Add-Type -ReferencedAssemblies $quietReferences -TypeDefinition @"
using System.Windows.Forms;
public class QuietForm : Form {
    protected override bool ShowWithoutActivation { get { return true; } }
    protected override CreateParams CreateParams {
        get {
            CreateParams parameters = base.CreateParams;
            // No activation, and no entry among the programs.
            parameters.ExStyle |= 0x08000000 | 0x00000080;
            return parameters;
        }
    }
}
"@

Add-Type -IgnoreWarnings -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class Native {
    [StructLayout(LayoutKind.Sequential)]
    struct CopyData { public IntPtr Mark; public int Length; public IntPtr Data; }
    [StructLayout(LayoutKind.Sequential)]
    public struct Rect { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)]
    public struct Point { public int X, Y; }
    [StructLayout(LayoutKind.Sequential)]
    struct MouseInput { public int X, Y; public uint Data, Flags, Time; public IntPtr Extra; }
    [StructLayout(LayoutKind.Sequential)]
    struct Input { public uint Type; public MouseInput Mouse; }
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct WindowClass {
        public uint Style; public IntPtr Procedure; public int ClassExtra, WindowExtra;
        public IntPtr Instance, Icon, Cursor, Brush; public string Menu; public string Name;
    }
    delegate bool Visit(IntPtr window, IntPtr extra);

    // One control inside a window.
    public class Part {
        public IntPtr Window;
        public string Class;
        public string Text;
        public Rect Area;
    }

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32.dll")]
    static extern IntPtr SendMessageTimeout(IntPtr window, uint message, IntPtr w, ref CopyData data,
        uint flags, uint timeout, out IntPtr result);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr SendMessageTimeout(IntPtr window, uint message, IntPtr w, string text,
        uint flags, uint timeout, out IntPtr result);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "SendMessageTimeoutW")]
    static extern IntPtr SendForText(IntPtr window, uint message, IntPtr w, StringBuilder text,
        uint flags, uint timeout, out IntPtr result);
    [DllImport("user32.dll", EntryPoint = "SendMessageTimeoutW")]
    static extern IntPtr SendPlain(IntPtr window, uint message, IntPtr w, IntPtr l,
        uint flags, uint timeout, out IntPtr result);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr window, uint message, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr window);
    [DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr window);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out Rect rect);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr window, out Rect rect);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr window, ref Point point);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr window, IntPtr dc, uint flags);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y,
        int width, int height, uint flags);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr window, int command);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern IntPtr GetParent(IntPtr window);
    [DllImport("user32.dll")] public static extern bool DestroyWindow(IntPtr window);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr window);
    [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] static extern uint SendInput(uint count, Input[] inputs, int size);
    [DllImport("user32.dll")] static extern void keybd_event(byte key, byte scan, uint flags, IntPtr extra);
    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(Point point);
    [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr window, uint flags);
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr parent, Visit visit, IntPtr extra);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern int GetClassName(IntPtr window, StringBuilder name, int length);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern ushort RegisterClassW(ref WindowClass description);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr CreateWindowExW(uint extended, string cls, string title, uint style, int x, int y,
        int width, int height, IntPtr parent, IntPtr menu, IntPtr instance, IntPtr extra);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr GetModuleHandleW(string name);
    [DllImport("kernel32.dll", CharSet = CharSet.Ansi)]
    static extern IntPtr GetProcAddress(IntPtr module, string name);

    // What Windows tells every window when light or dark is chosen.
    public static void AnnounceColors() {
        IntPtr result;
        SendMessageTimeout((IntPtr)0xFFFF, 0x001A, IntPtr.Zero, "ImmersiveColorSet", 2, 2000, out result);
    }

    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr dialog, int id);

    // Fills in a text box of another program.
    public static void SetText(IntPtr window, string text) {
        IntPtr result;
        SendMessageTimeout(window, 0x000C, IntPtr.Zero, text, 2, 3000, out result);
    }

    // A message to the program whose hidden window has this title.
    public static bool Send(string title, string text) {
        IntPtr window = FindWindowEx(IntPtr.Zero, IntPtr.Zero, "Blankr.Messages", title);
        if (window == IntPtr.Zero) return false;
        byte[] bytes = Encoding.UTF8.GetBytes(text);
        IntPtr memory = Marshal.AllocHGlobal(bytes.Length);
        Marshal.Copy(bytes, 0, memory, bytes.Length);
        CopyData data = new CopyData { Mark = (IntPtr)0x426C6E6B, Length = bytes.Length, Data = memory };
        IntPtr result;
        SendMessageTimeout(window, 0x004A, IntPtr.Zero, ref data, 2, 5000, out result);
        Marshal.FreeHGlobal(memory);
        return result == (IntPtr)1;
    }

    // A message with numbers only, and the window's answer.
    public static long Ask(IntPtr window, uint message, long w, long l) {
        IntPtr result;
        SendPlain(window, message, (IntPtr)w, (IntPtr)l, 2, 3000, out result);
        return result.ToInt64();
    }

    public static string ClassOf(IntPtr window) {
        StringBuilder name = new StringBuilder(256);
        GetClassName(window, name, name.Capacity);
        return name.ToString();
    }

    public static string TextOf(IntPtr window) {
        StringBuilder text = new StringBuilder(2048);
        IntPtr result;
        SendForText(window, 0x000D, (IntPtr)text.Capacity, text, 2, 1000, out result);
        return text.ToString();
    }

    // The first visible descendant of a window with this class.
    public static IntPtr Child(IntPtr parent, string cls) {
        IntPtr found = IntPtr.Zero;
        EnumChildWindows(parent, (window, extra) => {
            if (ClassOf(window) == cls && IsWindowVisible(window)) { found = window; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    // Every visible descendant of a window.
    public static Part[] Children(IntPtr parent) {
        List<Part> found = new List<Part>();
        EnumChildWindows(parent, (window, extra) => {
            if (IsWindowVisible(window)) {
                Rect area;
                GetWindowRect(window, out area);
                found.Add(new Part { Window = window, Class = ClassOf(window), Text = TextOf(window), Area = area });
            }
            return true;
        }, IntPtr.Zero);
        return found.ToArray();
    }

    // The first top-level window of a class that can be seen.
    public static IntPtr Shown(string cls) {
        IntPtr window = IntPtr.Zero;
        while ((window = FindWindowEx(IntPtr.Zero, window, cls, null)) != IntPtr.Zero) {
            if (IsWindowVisible(window)) return window;
        }
        return IntPtr.Zero;
    }

    // The class of the top-level window under a point of the screen.
    public static string ClassAt(int x, int y) {
        Point point = new Point { X = x, Y = y };
        return ClassOf(GetAncestor(WindowFromPoint(point), 2));
    }

    // A real click of the left mouse button.
    public static bool Click(int x, int y) {
        if (!SetCursorPos(x, y)) return false;
        Input[] inputs = new Input[2];
        inputs[0].Mouse.Flags = 0x0002;
        inputs[1].Mouse.Flags = 0x0004;
        return SendInput(2, inputs, Marshal.SizeOf(typeof(Input))) == 2;
    }

    public static void PressEscape() {
        keybd_event(0x1B, 0, 0, IntPtr.Zero);
        keybd_event(0x1B, 0, 2, IntPtr.Zero);
    }

    // A hidden window like the one another program listens on, to be found by its title.
    public static IntPtr Pretend(string title) {
        WindowClass description = new WindowClass();
        description.Procedure = GetProcAddress(GetModuleHandleW("user32.dll"), "DefWindowProcW");
        description.Instance = GetModuleHandleW(null);
        description.Name = "Blankr.Messages";
        RegisterClassW(ref description);
        return CreateWindowExW(0, "Blankr.Messages", title, 0, 0, 0, 0, 0, IntPtr.Zero, IntPtr.Zero,
            description.Instance, IntPtr.Zero);
    }
}
"@
# Coordinates are the screen's own pixels.
[Native]::SetProcessDPIAware() | Out-Null

# Which product this is, and what it should call itself.
$hasEditor = $ProductId -eq "com.blankr.app"
if (-not $PanelExecutable) {
    if (-not $Binaries) { throw "Pass -Binaries, or -PanelOnly with -PanelExecutable." }
    $PanelExecutable = Join-Path $Binaries "blankr-panel.exe"
}
if (-not $PanelOnly -and (-not $Binaries -or -not $hasEditor)) {
    throw "The editor is tested from -Binaries; pass -PanelOnly for a panel on its own."
}
$testId = "$ProductId.test"
$companionId = if ($hasEditor) { "com.buddi.app" } else { "com.blankr.app" }
$companionName = if ($hasEditor) { "buddi" } else { "blankr." }
$quitTitle = if ($hasEditor) { "Quit $ProductName Tray" } else { "Quit $ProductName" }

$Output = (New-Item -ItemType Directory -Force $Output).FullName
$work = Join-Path $Output "work"
Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
$data = (New-Item -ItemType Directory -Force (Join-Path $work "data")).FullName
$programs = (New-Item -ItemType Directory -Force (Join-Path $work "programs")).FullName
New-Item -ItemType Directory -Force (Join-Path $work "Desktop") | Out-Null
# The programs under the names they are installed with.
$panelProgram = if ($hasEditor) { "blankrPanel.exe" } else { Split-Path -Leaf $PanelExecutable }
Copy-Item $PanelExecutable (Join-Path $programs $panelProgram)
if (-not $PanelOnly) { Copy-Item (Join-Path $Binaries "blankr.exe") (Join-Path $programs "blankr.exe") }
$env:BLANKR_TEST_DIR = $work
$installedData = Join-Path $env:APPDATA $DataFolder
$installedDataBefore = Test-Path $installedData

$failures = [System.Collections.Generic.List[string]]::new()
$measurements = [System.Collections.Generic.List[string]]::new()
function Check($condition, [string] $what) {
    if ($condition) { Write-Host "  ok    $what" } else { Write-Host "  FAIL  $what"; $failures.Add($what) }
}

function Note([string] $what) {
    Write-Host "  note  $what"
    $measurements.Add($what)
}

# A part of the test that stopped short counts as a failure; the other parts still run.
function Stopped([string] $part, $problem) {
    Check $false "$part could not be finished: $problem (line $($problem.InvocationInfo.ScriptLineNumber))"
}

# Waits while this script's own windows keep answering.
function Rest([double] $seconds) {
    $until = (Get-Date).AddSeconds($seconds)
    do {
        [System.Windows.Forms.Application]::DoEvents()
        Start-Sleep -Milliseconds 50
    } while ((Get-Date) -lt $until)
}

function Wait-For([scriptblock] $condition, [int] $seconds = 15) {
    $until = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $until) {
        if (& $condition) { return $true }
        Rest 0.2
    }
    return $false
}

function Window([string] $class, [string] $title) {
    if ($title) { return [Native]::FindWindowEx([IntPtr]::Zero, [IntPtr]::Zero, $class, $title) }
    [Native]::FindWindowEx([IntPtr]::Zero, [IntPtr]::Zero, $class, [NullString]::Value)
}

function Panel-Window { Window "Blankr.Panel" "$ProductName panel" }

function Send-Message([string] $role, [string] $name, [string] $value = "") {
    if (-not [Native]::Send("$testId.$role", "$name`0$value")) {
        Check $false "the $role accepted the message $name"
    }
    Rest 0.7
}
function Panel-Send([string] $name, [string] $value = "") { Send-Message "panel" $name $value }
function Editor-Send([string] $name, [string] $value = "") { Send-Message "editor" $name $value }

# A window's controls, and the button among them with a name.
function Parts([IntPtr] $window) { [Native]::Children($window) }
function Button-Named([IntPtr] $window, [string] $name) {
    Parts $window | Where-Object { $_.Class -eq "Button" -and $_.Text -ceq $name } | Select-Object -First 1
}

# Tells a button's window it was clicked, as the button itself does.
function Press([IntPtr] $window, [string] $name) {
    $button = Button-Named $window $name
    if (-not $button) { Check $false "there is a button named $name"; return }
    [Native]::PostMessage([Native]::GetParent($button.Window), 0x0111, [IntPtr]::Zero, $button.Window) | Out-Null
    Rest 0.8
}

# Pictures

function Screenshot([string] $name) {
    $bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $picture = [System.Drawing.Bitmap]::new($bounds.Width, $bounds.Height)
    $graphics = [System.Drawing.Graphics]::FromImage($picture)
    $graphics.CopyFromScreen($bounds.Location, [System.Drawing.Point]::Empty, $bounds.Size)
    $picture.Save((Join-Path $Output "$name.png"))
    $graphics.Dispose(); $picture.Dispose()
}

function Window-Area([IntPtr] $window) {
    $rect = [Native+Rect]::new()
    [Native]::GetWindowRect($window, [ref] $rect) | Out-Null
    [pscustomobject]@{ X = $rect.Left; Y = $rect.Top; Width = $rect.Right - $rect.Left; Height = $rect.Bottom - $rect.Top }
}

# The part of a window its program draws, in screen coordinates.
function Inside([IntPtr] $window) {
    $rect = [Native+Rect]::new()
    [Native]::GetClientRect($window, [ref] $rect) | Out-Null
    $origin = [Native+Point]::new()
    [Native]::ClientToScreen($window, [ref] $origin) | Out-Null
    [pscustomobject]@{ X = $origin.X; Y = $origin.Y; Width = $rect.Right; Height = $rect.Bottom }
}

function Scale([IntPtr] $window) { [Native]::GetDpiForWindow($window) / 96.0 }

# One window, even where others cover it. Only a solid window comes out as it looks.
function Window-Shot([IntPtr] $window, [string] $name) {
    $area = Window-Area $window
    if ($area.Width -le 0 -or $area.Height -le 0) { return }
    $picture = [System.Drawing.Bitmap]::new($area.Width, $area.Height)
    $graphics = [System.Drawing.Graphics]::FromImage($picture)
    $dc = $graphics.GetHdc()
    [Native]::PrintWindow($window, $dc, 2) | Out-Null
    $graphics.ReleaseHdc($dc)
    $picture.Save((Join-Path $Output "$name.png"))
    $graphics.Dispose(); $picture.Dispose()
}

# The color of one point of a window, as "R,G,B".
function Pixel([IntPtr] $window, [int] $x, [int] $y) {
    $area = Window-Area $window
    $picture = [System.Drawing.Bitmap]::new($area.Width, $area.Height)
    $graphics = [System.Drawing.Graphics]::FromImage($picture)
    $dc = $graphics.GetHdc()
    [Native]::PrintWindow($window, $dc, 2) | Out-Null
    $graphics.ReleaseHdc($dc)
    $color = $picture.GetPixel($x, $y)
    $graphics.Dispose(); $picture.Dispose()
    "$($color.R),$($color.G),$($color.B)"
}

# The average color on screen of a small square, as three numbers.
function Spot([int] $x, [int] $y) {
    $picture = [System.Drawing.Bitmap]::new(5, 5)
    $graphics = [System.Drawing.Graphics]::FromImage($picture)
    $graphics.CopyFromScreen($x - 2, $y - 2, 0, 0, $picture.Size)
    $red = 0; $green = 0; $blue = 0
    for ($i = 0; $i -lt 5; $i++) {
        for ($j = 0; $j -lt 5; $j++) {
            $color = $picture.GetPixel($i, $j)
            $red += $color.R; $green += $color.G; $blue += $color.B
        }
    }
    $graphics.Dispose(); $picture.Dispose()
    [int][math]::Round($red / 25); [int][math]::Round($green / 25); [int][math]::Round($blue / 25)
}

# The largest difference between two colors, channel by channel.
function Apart($one, $other) {
    $most = 0
    foreach ($i in 0, 1, 2) { $most = [math]::Max($most, [math]::Abs($one[$i] - $other[$i])) }
    $most
}

# In front of everything, and back among the other windows.
function Raise([IntPtr] $window) { [Native]::SetWindowPos($window, [IntPtr](-1), 0, 0, 0, 0, 0x13) | Out-Null }
function Lower([IntPtr] $window) { [Native]::SetWindowPos($window, [IntPtr](-2), 0, 0, 0, 0, 0x13) | Out-Null }

# A plain window over the whole screen, with the window under test in front of it.
function Open-Backdrop([IntPtr] $window, [string] $color) {
    $backdrop = [QuietForm]::new()
    $backdrop.FormBorderStyle = "None"
    $backdrop.StartPosition = "Manual"
    $backdrop.ShowInTaskbar = $false
    $backdrop.Bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $backdrop.BackColor = [System.Drawing.Color]::FromName($color)
    $backdrop.Show()
    Rest 0.3
    Raise $backdrop.Handle
    Raise $window
    $backdrop
}

function Close-Backdrop($backdrop, [IntPtr] $window) {
    $backdrop.Close()
    $backdrop.Dispose()
    Lower $window
}

# A point on the bare desktop, if some part of it shows.
function Desktop-Point {
    foreach ($y in 20, 120, 240, 360) {
        foreach ($x in 20, 140, 320, 520) {
            if ([Native]::ClassAt($x, $y) -in "Progman", "WorkerW") { return @($x, $y) }
        }
    }
}

# Places that should all be one solid color.
function Check-Solid($places, [string] $color, [string] $what) {
    $wrong = @(foreach ($place in $places.Keys) {
        $seen = @(Spot $places[$place][0] $places[$place][1]) -join ","
        if ($seen -ne $color) { "$place is $seen" }
    })
    $detail = if ($wrong.Count) { ": " + ($wrong -join "; ") } else { "" }
    Check ($wrong.Count -eq 0) "$what$detail"
}

# Puts a window on glass in front of plain colors and compares empty places of it: every
# part should be as see-through as every other. Answers how much the first place changes
# between a red and a green backdrop, which is 0 where Windows shows no material.
function Check-Glass([IntPtr] $window, $places, [string] $name) {
    $backdrop = Open-Backdrop $window "Gray"
    $first = @{}
    try {
        [Native]::SetForegroundWindow($window) | Out-Null
        foreach ($shade in "Gray", "Red", "Lime") {
            $backdrop.BackColor = [System.Drawing.Color]::FromName($shade)
            $backdrop.Refresh()
            # Again for each color: a window that has just come forward by itself can
            # leave the backdrop above it.
            Raise $window
            Rest 1.5
            $reference = $null; $worst = 0
            $seen = @(foreach ($place in $places.Keys) {
                $color = @(Spot $places[$place][0] $places[$place][1])
                if ($null -eq $reference) { $reference = $color }
                $worst = [math]::Max($worst, (Apart $reference $color))
                "$place $($color -join ',')"
            })
            $first[$shade] = $reference
            Note "$name glass over $($shade.ToLower()): $($seen -join '; ')"
            Check ($worst -le 12) "$name glass is even over $($shade.ToLower()) (largest difference $worst)"
            Screenshot "$name-glass-$($shade.ToLower())"
        }
    } finally {
        Close-Backdrop $backdrop $window
    }
    Apart $first["Red"] $first["Lime"]
}

function Report-Material([int] $change, [string] $name) {
    if ($change -gt 10) {
        Note "$name glass shows what is behind it (changes by $change between red and green)"
    } else {
        Note "$name glass does NOT change with what is behind it ($change): this machine shows no material"
    }
}

$personalize = "HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Themes\Personalize"
function Personal([string] $name) {
    (Get-ItemProperty $personalize -Name $name -ErrorAction SilentlyContinue).$name
}
function Set-Personal([string] $name, $value) {
    if ($null -eq $value) {
        Remove-ItemProperty $personalize -Name $name -ErrorAction SilentlyContinue
    } else {
        New-ItemProperty $personalize -Name $name -Value $value -PropertyType DWord -Force | Out-Null
    }
    [Native]::AnnounceColors()
    Rest 0.9
}

function Query([string] $database, [string] $sql) {
    $script = "import sqlite3, sys; c = sqlite3.connect(sys.argv[1]); " +
        "print('\n'.join('|'.join(str(v) for v in row) for row in c.execute(sys.argv[2])))"
    $path = Join-Path $data "Panel\$database"
    if (-not (Test-Path $path)) { return "" }
    (python -I -c $script $path $sql) -join "`n"
}

function Start-Program([string] $name, [string[]] $arguments, [string] $log) {
    $options = @{
        FilePath = Join-Path $programs $name
        PassThru = $true
        RedirectStandardError = Join-Path $Output "$log.err.txt"
        RedirectStandardOutput = Join-Path $Output "$log.out.txt"
    }
    if ($arguments) { $options.ArgumentList = $arguments }
    $process = Start-Process @options
    $process.Handle | Out-Null   # Keeps the exit code readable after it ends.
    $process
}

# The lines a running program has written so far that begin a certain way.
function Lines([string] $log, [string] $start) {
    $path = Join-Path $Output "$log.err.txt"
    if (-not (Test-Path $path)) { return }
    $stream = [System.IO.File]::Open($path, "Open", "Read", "ReadWrite")
    try { $text = [System.IO.StreamReader]::new($stream).ReadToEnd() } finally { $stream.Dispose() }
    $text -split "`r?`n" | Where-Object { $_.StartsWith($start) }
}

function Memory($process) {
    $process.Refresh()
    "{0:N1} MB working set, {1:N1} MB private" -f ($process.WorkingSet64 / 1MB), ($process.PrivateMemorySize64 / 1MB)
}

function Measure-Idle($process, [string] $what) {
    $measurements.Add("${what}: $(Memory $process)")
    $before = $process.TotalProcessorTime
    Rest 10
    $process.Refresh()
    $used = ($process.TotalProcessorTime - $before).TotalMilliseconds
    $measurements.Add("$what, processor time over 10 idle seconds: $used ms")
}

function Settings { Get-Content (Join-Path $data "settings.json") -Raw | ConvertFrom-Json }

# Screen recordings

$desktopFolder = Join-Path $work "Desktop"
function Videos { @(Get-ChildItem $desktopFolder -Filter "*.mp4" | ForEach-Object { $_.FullName }) }

# Waits for one video that was not there before.
function New-Video($before) {
    $found = Wait-For { @(Videos | Where-Object { $_ -notin $before }).Count -gt 0 } 45
    if ($found) { Videos | Where-Object { $_ -notin $before } | Select-Object -First 1 }
}

# The same for recordings of sound.
function Sounds { @(Get-ChildItem $desktopFolder -Filter "*.m4a" | ForEach-Object { $_.FullName }) }

function New-Sound($before) {
    $found = Wait-For { @(Sounds | Where-Object { $_ -notin $before }).Count -gt 0 } 45
    if ($found) { Sounds | Where-Object { $_ -notin $before } | Select-Object -First 1 }
}

# Read from the MP4 itself: its index holds the length in "mvhd" and the picture's
# size at the end of "tkhd". The index comes after the pictures, so it is looked for
# from the end.
function Video-Facts([string] $video) {
    $bytes = [System.IO.File]::ReadAllBytes($video)
    $letters = [System.Text.Encoding]::GetEncoding(28591).GetString($bytes)   # One character a byte.
    $number = {
        param([int] $at, [int] $count)
        $value = 0L
        for ($i = 0; $i -lt $count; $i++) { $value = $value * 256 + $bytes[$at + $i] }
        $value
    }
    $movie = $letters.LastIndexOf("mvhd", [System.StringComparison]::Ordinal) + 4
    $track = $letters.LastIndexOf("tkhd", [System.StringComparison]::Ordinal) - 4
    if ($movie -lt 4 -or $track -lt 0) { return [pscustomobject]@{ Width = 0; Height = 0; Seconds = 0.0 } }
    $long = $bytes[$movie] -eq 1
    $scale = & $number ($movie + $(if ($long) { 20 } else { 12 })) 4
    $length = & $number ($movie + $(if ($long) { 24 } else { 16 })) $(if ($long) { 8 } else { 4 })
    $end = $track + (& $number $track 4)
    [pscustomobject]@{
        Width = [int](& $number ($end - 8) 2)
        Height = [int](& $number ($end - 4) 2)
        Seconds = [math]::Round($length / $scale, 2)
    }
}

# The size a recording of this many pixels should have: at most 1440p, never enlarged.
function Video-Size([int] $width, [int] $height) {
    $scale = [math]::Min(1.0, [math]::Min(1440 / [math]::Min($width, $height), 4096 / [math]::Max($width, $height)))
    foreach ($side in $width, $height) {
        $scaled = [int][math]::Round($side * $scale, [MidpointRounding]::AwayFromZero)
        $scaled - ($scaled % 2)
    }
}

# "red", "blue" or the numbers, at a place in a video given as fractions of its size.
function Frame-Color([string] $video, [double] $at, [double] $x, [double] $y) {
    $seen = & $RecorderTool $video pixel $at $x $y
    $red, $green, $blue = @($seen -split "," | ForEach-Object { [int]$_ })
    if ($red -gt 170 -and $green -lt 90 -and $blue -lt 90) { return "red" }
    if ($blue -gt 170 -and $red -lt 90 -and $green -lt 90) { return "blue" }
    "$seen"
}

# The whole screen red above its middle and blue below, in front of everything.
function Open-Halves {
    $form = [QuietForm]::new()
    $form.FormBorderStyle = "None"
    $form.StartPosition = "Manual"
    $form.ShowInTaskbar = $false
    $form.Bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $form.BackColor = [System.Drawing.Color]::Blue
    $top = [System.Windows.Forms.Panel]::new()
    $top.BackColor = [System.Drawing.Color]::Red
    $top.SetBounds(0, 0, $form.Width, [int]($form.Height / 2))
    $form.Controls.Add($top)
    $form.Show()
    Rest 0.3
    Raise $form.Handle
    Rest 0.5
    $form
}

$panel = $null; $editor = $null; $pretend = [IntPtr]::Zero
New-Item $personalize -ErrorAction SilentlyContinue | Out-Null
$themeBefore = Personal "AppsUseLightTheme"
$effectsBefore = Personal "EnableTransparency"
try {
    Set-Personal "AppsUseLightTheme" 0
    Set-Personal "EnableTransparency" 1
    '{ "runInBackground": true, "glassTransparency": 0 }' | Set-Content (Join-Path $data "settings.json")

    Write-Host "Tray helper"
    $panel = Start-Program $panelProgram @("--show", "notes") "panel"
    Check (Wait-For { (Panel-Window) -ne [IntPtr]::Zero }) "the panel opens, titled '$ProductName panel'"
    $window = Panel-Window
    Rest 1
    Check ([Native]::IsWindowVisible($window)) "the panel is visible"
    Check ((Window "Blankr.Hub" "$ProductName tray") -ne [IntPtr]::Zero) "its tray window carries the product's name"
    Window-Shot $window "panel-notes-empty"

    try {
        Write-Host "Quick Notes"
        Panel-Send "testKey" "78,1"   # Ctrl+N
        $text = [Native]::Child($window, "RICHEDIT50W")
        Check ($text -ne [IntPtr]::Zero) "a new note has a text area"
        foreach ($character in "Smoke test note".ToCharArray()) {
            [Native]::PostMessage($text, 0x0102, [IntPtr][int]$character, [IntPtr]1) | Out-Null
        }
        Rest 2
        Check ((Query "notes.db" "select body from notes where deleted_at is null") -eq "Smoke test note") `
            "typing is saved"
        Window-Shot $window "panel-notes"
    } catch { Stopped "Quick Notes" $_ }

    try {
        Write-Host "Clipboard History"
        Panel-Send "showPanel" "clipboard"
        Window-Shot $window "panel-clipboard-off"
        Set-Clipboard "copied before recording was on"
        Rest 1
        Check ((Query "clipboard.db" "select count(*) from items") -eq "0") "nothing is recorded until it is turned on"
        Panel-Send "testTool" "record"
        Set-Clipboard "hello from the smoke test"
        Check (Wait-For { (Query "clipboard.db" "select count(*) from items") -eq "1" }) "copied text is recorded"

        $private = [System.Windows.Forms.DataObject]::new()
        $private.SetData([System.Windows.Forms.DataFormats]::UnicodeText, "marked private by its app")
        $private.SetData("ExcludeClipboardContentFromMonitorProcessing",
            [System.IO.MemoryStream]::new([byte[]](1, 0, 0, 0)))
        [System.Windows.Forms.Clipboard]::SetDataObject($private, $true)
        Rest 1
        Set-Clipboard "ghp_abcdefghijklmnopqrstuvwxyz0123456789"
        Rest 1
        Check ((Query "clipboard.db" "select count(*) from items") -eq "1") `
            "private copies and access tokens are skipped"

        $image = [System.Drawing.Bitmap]::new(120, 80)
        $graphics = [System.Drawing.Graphics]::FromImage($image)
        $graphics.Clear([System.Drawing.Color]::SteelBlue); $graphics.Dispose()
        [System.Windows.Forms.Clipboard]::SetImage($image)
        Check (Wait-For { (Query "clipboard.db" "select count(*) from items where title like 'Image 120%'") -eq "1" }) `
            "a copied image is recorded"

        $files = [System.Collections.Specialized.StringCollection]::new()
        $files.Add((Join-Path $programs $panelProgram)) | Out-Null
        [System.Windows.Forms.Clipboard]::SetFileDropList($files)
        $copied = "select count(*) from items where text like '%$panelProgram'"
        Check (Wait-For { (Query "clipboard.db" $copied) -eq "1" }) "copied files are recorded"
        Rest 1
        Window-Shot $window "panel-clipboard"

        # Reopened, so the newest entry is the one selected.
        Panel-Send "testKey" "27,0"
        Panel-Send "showPanel" "clipboard"
        Panel-Send "testKey" "40,0"   # Down: from the newest to the one before it, the image.
        Panel-Send "testKey" "13,0"   # Return
        Check ([System.Windows.Forms.Clipboard]::ContainsImage()) "choosing an entry puts it back on the clipboard"
        Check ((Query "clipboard.db" "select count(*) from items") -eq "3") "putting it back adds no new entry"
    } catch { Stopped "Clipboard History" $_ }

    try {
        Write-Host "Pasting from Clipboard History"
        # A window of the test's own with the cursor in the second of two fields.
        # The runner's own terminal sits on top and would take the click meant for the panel.
        $terminal = Window "CASCADIA_HOSTING_WINDOW_CLASS"
        if ($terminal -ne [IntPtr]::Zero) { [Native]::ShowWindow($terminal, 6) | Out-Null; Rest 0.5 }
        $target = [System.Windows.Forms.Form]::new()
        try {
            $target.StartPosition = "Manual"
            $target.Bounds = [System.Drawing.Rectangle]::new(0, 0, 320, 160)
            $other = [System.Windows.Forms.TextBox]::new()
            $other.SetBounds(10, 10, 280, 24)
            $field = [System.Windows.Forms.TextBox]::new()
            $field.SetBounds(10, 50, 280, 24)
            $target.Controls.AddRange(@($other, $field))
            $script:keysSeen = [System.Collections.Generic.List[string]]::new()
            $field.add_KeyDown({ param($from, $key) $script:keysSeen.Add("second:$($key.KeyData)") })
            $other.add_KeyDown({ param($from, $key) $script:keysSeen.Add("first:$($key.KeyData)") })
            $target.Show()
            Set-Clipboard "pasted by the smoke test"
            Check (Wait-For { (Query "clipboard.db" "select count(*) from items") -eq "4" }) "the text to paste is recorded"
            Set-Clipboard "something else"
            Check (Wait-For { (Query "clipboard.db" "select count(*) from items") -eq "5" }) "and something after it"

            Panel-Send "testKey" "27,0"
            # A real click, as a person would: a script in the background may not take the front.
            $target.TopMost = $true
            Rest 0.3
            $inField = $field.PointToScreen([System.Drawing.Point]::new(140, 12))
            [Native]::Click($inField.X, $inField.Y) | Out-Null
            Rest 0.5
            $target.TopMost = $false
            Check (([Native]::GetForegroundWindow() -eq $target.Handle) -and $field.Focused) "the field to paste into is in front"
            Panel-Send "showPanel" "clipboard"
            Rest 1
            $list = Parts $window | Where-Object { $_.Class -eq "ListBox" } | Select-Object -First 1
            Check ([bool] $list) "the panel is open with its list (visible $([Native]::IsWindowVisible($window)))"
            Raise $window
            # The second row: the text to paste.
            $s = Scale $window
            $x = [int](($list.Area.Left + $list.Area.Right) / 2); $y = [int]($list.Area.Top + 62 * $s)
            Check ([Native]::ClassAt($x, $y) -eq "Blankr.Panel") "the click will land on the panel (on $([Native]::ClassAt($x, $y)))"
            [Native]::Click($x, $y) | Out-Null
            Check (Wait-For { $field.Text -eq "pasted by the smoke test" } 6) `
                "a click on an entry pastes it into the field that had the cursor (got '$($field.Text)')"
            if ($field.Text -ne "pasted by the smoke test") {
                Note ("paste: keys seen [$($script:keysSeen -join '; ')], clipboard text '$([System.Windows.Forms.Clipboard]::GetText())', " +
                    "field focused $($field.Focused), target in front $([Native]::GetForegroundWindow() -eq $target.Handle)")
            }
            Check ($other.Text -eq "") "and nowhere else"
            Check (-not [Native]::IsWindowVisible($window)) "the panel is gone after pasting"
        } finally {
            Lower $window
            $target.Close()
            $target.Dispose()
        }
    } catch { Stopped "Pasting from Clipboard History" $_ }

    try {
        Write-Host "Keep Awake and Cleaning Mode"
        Panel-Send "showPanel" "other"
        Panel-Send "testTool" "awake"
        $reason = [regex]::Escape("$ProductName Keep Awake")
        $requests = (powercfg /requests) -join "`n"
        Check ($requests -cmatch $reason) "Keep Awake is registered with Windows under the product's name"
        Window-Shot $window "panel-other-awake"
        Panel-Send "testTool" "awake"
        Check (-not (((powercfg /requests) -join "`n") -cmatch $reason)) "switching it off releases it"
        Panel-Send "testTool" "cleaning"
        Check ((Window "Blankr.Cleaning" "$ProductName Cleaning Mode") -ne [IntPtr]::Zero) `
            "Cleaning Mode covers the screen"
        Screenshot "cleaning"
        Panel-Send "testExitKeys" "1"
        Rest 4
        Check ((Window "Blankr.Cleaning") -eq [IntPtr]::Zero) "holding both Shift keys ends it"
    } catch { Stopped "Keep Awake and Cleaning Mode" $_ }

    try {
        Write-Host "Settings and themes"
        Panel-Send "showPanel" "settings"
        Check ((Pixel $window 12 12) -eq "0,0,0") "dark and solid is pure black"
        Window-Shot $window "panel-settings-dark"
        $names = @(Parts $window | ForEach-Object { $_.Text })
        Check ($names -ccontains $quitTitle) "settings offer '$quitTitle'"
        $trayBox = @($names | Where-Object { $_ -like "Keep running in the system tray*" }).Count
        Check (($trayBox -gt 0) -eq $hasEditor) "only the editor's panel offers to keep running in the tray"
        Check ($names -ccontains "Theme: System, selected") "the theme follows Windows to begin with"

        Press $window "Theme: Light"
        Check ((Settings).appearance -eq "light") "choosing a theme saves it"
        Check ((Pixel $window 12 12) -eq "255,255,255") "Light while Windows is dark turns the panel white"
        Check ([bool](Button-Named $window "Theme: Light, selected")) "the chosen theme is marked"
        Window-Shot $window "panel-settings-forced-light"
        Panel-Send "testTheme" "dark"
        Check ((Pixel $window 12 12) -eq "0,0,0") "Dark while Windows is dark is black"
        Panel-Send "testTheme" "system"
        Check ((Pixel $window 12 12) -eq "0,0,0") "System follows a dark Windows"
        Set-Personal "AppsUseLightTheme" 1
        Check ((Pixel $window 12 12) -eq "255,255,255") "switching Windows to light turns the open panel pure white"
        Window-Shot $window "panel-settings-light"
        foreach ($tab in "notes", "clipboard", "other") {
            Panel-Send "showPanel" $tab
            Window-Shot $window "panel-$tab-light"
        }
        Panel-Send "showPanel" "settings"
        Press $window "Theme: Dark"
        Check ((Pixel $window 12 12) -eq "0,0,0") "Dark while Windows is light turns the panel black"
        Window-Shot $window "panel-settings-forced-dark"
        Panel-Send "testTheme" "light"
        Check ((Pixel $window 12 12) -eq "255,255,255") "Light while Windows is light is white"
        Panel-Send "testTheme" "system"
        Check ((Pixel $window 12 12) -eq "255,255,255") "System follows a light Windows"
        Set-Personal "AppsUseLightTheme" 0
        Check ((Pixel $window 12 12) -eq "0,0,0") "and back to pure black"

        Write-Host "The other product"
        $warning = "$companionName is running too and keeps a history of its own*"
        Panel-Send "showPanel" "settings"
        Check (@(Parts $window | Where-Object { $_.Text -clike $warning }).Count -eq 0) `
            "nothing is said about $companionName while it is not running"
        $pretend = [Native]::Pretend("$companionId.test.panel")
        Panel-Send "showPanel" "notes"
        Panel-Send "showPanel" "settings"
        Check (@(Parts $window | Where-Object { $_.Text -clike $warning }).Count -eq 1) `
            "settings say that $companionName keeps a history too"
        Window-Shot $window "panel-settings-companion"
        [Native]::DestroyWindow($pretend) | Out-Null
        $pretend = [IntPtr]::Zero
    } catch { Stopped "Settings and themes" $_ }

    try {
        Write-Host "Tabs and System Monitor"
        Panel-Send "showPanel" "notes"
        $tabNames = "Quick Notes", "Clipboard History", "Recorder", "System Monitor", "App Manager", "Cleaner", "Other"
        $tabs = @(foreach ($name in $tabNames) { Button-Named $window $name })
        Check ($tabs.Count -eq 7) "the panel has seven tabs"
        $lefts = @($tabs | ForEach-Object { $_.Area.Left })
        Check (($lefts -join ",") -eq (($lefts | Sort-Object) -join ",")) "in order: $($tabNames -join ', ')"
        Press $window "App Manager"
        Check (@(Parts $window | Where-Object { $_.Text -ceq "Quit Apps on Close" }).Count -ge 1) `
            "the App Manager tab opens and shows its page"
        Press $window "Cleaner"
        Check (@(Parts $window | Where-Object { $_.Text -ceq "Clutter" }).Count -ge 1) `
            "the Cleaner tab opens and shows its page"
        foreach ($theme in "dark", "light") {
            Panel-Send "testTheme" $theme
            Press $window "Quick Notes"
            Window-Shot $window "panel-tab-notes-$theme"
            Press $window "Clipboard History"
            Window-Shot $window "panel-tab-clipboard-$theme"
            $before = @(Lines "panel" "system reading: ").Count
            Press $window "System Monitor"
            Check (Wait-For { @(Lines "panel" "system reading: ").Count -ge $before + 3 } 12) `
                "the System tab keeps reading while shown ($theme)"
            Window-Shot $window "panel-tab-system-$theme"
            $bar = Parts $window | Where-Object { $_.Class -eq "ScrollBar" } | Select-Object -First 1
            if ($bar) {
                $page = [Native]::GetParent($bar.Window)
                foreach ($step in 1..4) { [Native]::Ask($page, 0x0115, 3, $bar.Window.ToInt64()) | Out-Null }
                Rest 0.5
                Window-Shot $window "panel-tab-system-$theme-end"
            }
            Press $window "Recorder"
            Window-Shot $window "panel-tab-recorder-$theme"
            Press $window "App Manager"
            Window-Shot $window "panel-tab-apps-$theme"
            Press $window "Cleaner"
            Window-Shot $window "panel-tab-cleaner-$theme"
            Press $window "Other"
            Window-Shot $window "panel-tab-other-$theme"
        }
        Panel-Send "testTheme" "system"
        Rest 1
        $count = @(Lines "panel" "system reading: ").Count
        Rest 5
        Check (@(Lines "panel" "system reading: ").Count -eq $count) "reading stops when the tab is left"
        Panel-Send "showPanel" "system"
        Check (Wait-For { @(Lines "panel" "system reading: ").Count -gt $count } 8) "and starts again when shown"
        Panel-Send "testKey" "27,0"
        Rest 1
        $count = @(Lines "panel" "system reading: ").Count
        Rest 5
        Check (@(Lines "panel" "system reading: ").Count -eq $count) "reading stops when the panel is closed"
        $measurements.Add("Last reading: $(Lines 'panel' 'system reading: ' | Select-Object -Last 1)")
        foreach ($line in (Lines "panel" "system reading time: " | Select-Object -First 3)) { $measurements.Add($line) }
        foreach ($line in (Lines "panel" "system reading time: " | Select-Object -Last 3)) { $measurements.Add($line) }
    } catch { Stopped "Tabs and System Monitor" $_ }

    try {
        Write-Host "Glass in the panel"
        Panel-Send "testGlass" "60"
        Check ((Settings).glassTransparency -eq 60) "the glass setting is saved"
        Panel-Send "showPanel" "notes"
        if ([Native]::Child($window, "RICHEDIT50W") -eq [IntPtr]::Zero) { Panel-Send "testKey" "78,1" }
        $inside = Inside $window
        $s = Scale $window
        $note = Parts $window | Where-Object { $_.Class -eq "RICHEDIT50W" } | Select-Object -First 1
        $places = [ordered]@{
            "header" = @(($inside.X + 12 * $s), ($inside.Y + 22 * $s))
        }
        if ($note) {
            $places["note text"] = @((($note.Area.Left + $note.Area.Right) / 2), ($note.Area.Bottom - 12 * $s))
        } else {
            Check $false "the notes page has a text area"
        }
        Report-Material (Check-Glass $window $places "panel-dark-notes") "Panel"
        Panel-Send "testTheme" "light"
        Check-Glass $window $places "panel-light-notes" | Out-Null
        Panel-Send "testTheme" "dark"
        Panel-Send "showPanel" "settings"
        $places = [ordered]@{
            "header" = @(($inside.X + 12 * $s), ($inside.Y + 22 * $s))
            "page margin" = @(($inside.X + 8 * $s), ($inside.Y + $inside.Height * 0.6))
        }
        $change = Check-Glass $window $places "panel-dark-settings"

        # The slider changes the open panel: more transparency lets more through.
        $backdrop = Open-Backdrop $window "Red"
        try {
            Panel-Send "testGlass" "20"
            Rest 1
            $little = @(Spot $places["header"][0] $places["header"][1])
            Panel-Send "testGlass" "90"
            Rest 1
            $much = @(Spot $places["header"][0] $places["header"][1])
            Note "panel header over red: 20% $($little -join ','), 90% $($much -join ',')"
            if ($change -gt 10) { Check ($much[0] -gt $little[0]) "more transparency lets more through" }
            Screenshot "panel-glass-90"
            Panel-Send "testGlass" "0"
            Rest 1
            Check-Solid $places "0,0,0" "no transparency is pure black over any background"
            Panel-Send "testTheme" "light"
            Rest 1
            Check-Solid $places "255,255,255" "and pure white in light"
            # Losing and regaining the keyboard must not paint Windows' own frame
            # over the panel's edges.
            Panel-Send "testTheme" "dark"
            $edges = [ordered]@{
                "left edge" = @(($inside.X + 4), ($inside.Y + 22 * $s))
                "right edge" = @(($inside.X + $inside.Width - 5), ($inside.Y + 22 * $s))
                "top edge" = @(($inside.X + 40 * $s), ($inside.Y + 4))
            }
            foreach ($active in 0, 1, 0) { [Native]::Ask($window, 0x0086, $active, 0) | Out-Null }
            Rest 1
            Check-Solid $edges "0,0,0" "the edges stay the panel's own when the keyboard comes and goes"
            Screenshot "panel-edges"
        } finally {
            Close-Backdrop $backdrop $window
        }
        Panel-Send "testTheme" "system"
        Panel-Send "testGlass" "60"
        Screenshot "panel-dark-glass"
    } catch { Stopped "Glass in the panel" $_ }

    try {
        Write-Host "Closing on a click by the clock"
        Panel-Send "showPanel" "other"
        $s = Scale $window
        Raise $window
        $inside = Inside $window
        [Native]::Click([int]($inside.X + 50 * $s), [int]($inside.Y + 22 * $s)) | Out-Null
        Rest 1.5
        Check ([Native]::IsWindowVisible($window)) "a click on the panel leaves it open"
        Lower $window

        $desktop = @(Desktop-Point)
        if ($desktop.Count -ne 2) {
            (New-Object -ComObject Shell.Application).MinimizeAll()
            Rest 1.5
            Panel-Send "showPanel" "other"
            $desktop = @(Desktop-Point)
        }
        if ($desktop.Count -eq 2) {
            [Native]::Click($desktop[0], $desktop[1]) | Out-Null
            Check (Wait-For { -not [Native]::IsWindowVisible($window) } 6) "a click on the desktop closes it"
        } else {
            Note "no bare desktop could be found to click"
        }

        # Another program coming to the front closes it too.
        Panel-Send "showPanel" "other"
        Rest 1
        $other = [System.Windows.Forms.Form]::new()
        try {
            $other.StartPosition = "Manual"
            $other.ShowInTaskbar = $false
            $other.Bounds = [System.Drawing.Rectangle]::new(0, 0, 200, 120)
            $other.Show()
            [Native]::SetForegroundWindow($other.Handle) | Out-Null
            Check (Wait-For { -not [Native]::IsWindowVisible($window) } 6) "switching to another program closes it"
        } finally {
            $other.Close()
            $other.Dispose()
        }

        $taskbar = Window "Shell_TrayWnd"
        $notify = [IntPtr]::Zero
        if ($taskbar -ne [IntPtr]::Zero) {
            $notify = [Native]::FindWindowEx($taskbar, [IntPtr]::Zero, "TrayNotifyWnd", [NullString]::Value)
        }
        $area = if ($notify -ne [IntPtr]::Zero) { Window-Area $notify }
        if ($area -and $area.Width -gt 60) {
            if (-not [Native]::IsWindowVisible($window)) { Panel-Send "showPanel" "other" }
            # The clock stands just inside the right end; the very end shows the desktop.
            $x = [int]($area.X + $area.Width - 40 * $s)
            $y = [int]($area.Y + $area.Height / 2)
            Note "clicking the clock at $x,$y, on a window of class $([Native]::ClassAt($x, $y))"
            [Native]::Click($x, $y) | Out-Null
            Check (Wait-For { -not [Native]::IsWindowVisible($window) } 6) "a click on the clock closes the panel"
            Screenshot "after-clock-click"
            # The clock opened Windows' own notification list, which would cover everything
            # tested after this.
            [Native]::Click($x, $y) | Out-Null
            Rest 1
            [Native]::PressEscape()
            Stop-Process -Name ShellExperienceHost -Force -ErrorAction SilentlyContinue
            Rest 2
        } else {
            Note "this machine shows no notification area; closing on its clicks was not checked"
        }
    } catch { Stopped "Closing on a click by the clock" $_ }

    $halves = $null
    try {
        Write-Host "Screen Recorder"
        $screen = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
        Panel-Send "showPanel" "recorder"
        Check ([bool](Button-Named $window "Screen Recording, selected")) "screen recording is chosen to begin with"
        Check ([bool](Button-Named $window "Entire screen, selected")) "the entire screen is chosen to begin with"
        Check ([bool](Button-Named $window "Record")) "there is a Record button"
        $halves = Open-Halves
        $before = Videos
        $whole = [System.Diagnostics.Stopwatch]::StartNew()
        Press $window "Record"
        Check (Wait-For { [Native]::Shown("Blankr.Indicator") -ne [IntPtr]::Zero } 15) `
            "a recording indicator appears"
        $indicator = [Native]::Shown("Blankr.Indicator")
        Check (-not [Native]::IsWindowVisible($window)) "the panel steps aside when recording starts"
        # Both are put where the recording would see them if they were not left out.
        Raise $indicator
        Panel-Send "showPanel" "recorder"
        Raise $window
        $bar = Window-Area $indicator
        $open = Window-Area $window
        Rest 3
        Check ([bool](Button-Named $window "Pause") -and [bool](Button-Named $window "Stop")) `
            "the tab offers Pause and Stop while recording"
        $paused = [System.Diagnostics.Stopwatch]::StartNew()
        Press $indicator "Pause"
        Check ([bool](Button-Named $indicator "Resume")) "pausing turns Pause into Resume"
        Rest 2
        $paused.Stop()
        Press $indicator "Resume"
        Check ([bool](Button-Named $indicator "Pause")) "and resuming turns it back"
        Rest 1.5
        $whole.Stop()
        Press $indicator "Stop"
        $video = New-Video $before
        Check ([bool]$video) "stopping saves a video to the Desktop"
        Check (Wait-For { [Native]::Shown("Blankr.Indicator") -eq [IntPtr]::Zero } 10) "the indicator goes away"
        Check (Wait-For { [bool](Button-Named $window "Show in folder") } 10) "the panel says where it was saved"
        Window-Shot $window "panel-recorder-saved"
        if ($video) {
            $pattern = "^" + [regex]::Escape($ProductName) + " recording \d{4}-\d\d-\d\d at \d\d\.\d\d\.\d\d( \d+)?\.mp4$"
            Check ((Split-Path -Leaf $video) -cmatch $pattern) "it is named by date and time ($(Split-Path -Leaf $video))"
            $facts = Video-Facts $video
            $size = Video-Size $screen.Width $screen.Height
            Check ($facts.Width -eq $size[0] -and $facts.Height -eq $size[1]) `
                "it is $($size[0]) x $($size[1]) (it is $($facts.Width) x $($facts.Height))"
            $expected = $whole.Elapsed.TotalSeconds - $paused.Elapsed.TotalSeconds
            Check ($facts.Seconds -gt $expected - 2.5 -and $facts.Seconds -lt $expected + 0.7) `
                "the pause is left out ($($facts.Seconds) s of about $([math]::Round($expected, 1)) s)"
            $measurements.Add("Recording: $((Get-Item $video).Length) bytes for $($facts.Seconds) s")
            if ($RecorderTool) {
                $seen = Frame-Color $video 2 0.03 0.03
                Check ($seen -eq "red") "the top of the screen is at the top of the video ($seen)"
                # Above the taskbar, which now and then comes back over the backdrop.
                $seen = Frame-Color $video 2 0.03 0.88
                Check ($seen -eq "blue") "and the bottom at the bottom ($seen)"
                $x = ($bar.X + $bar.Width * 0.12) / $screen.Width
                $y = ($bar.Y + $bar.Height / 2) / $screen.Height
                $seen = Frame-Color $video 2 $x $y
                Check ($seen -eq "red") "the recording indicator is not in the video ($seen)"
                $x = ($open.X + $open.Width / 2) / $screen.Width
                $y = ($open.Y + $open.Height * 0.85) / $screen.Height
                $behind = if ($y -lt 0.5) { "red" } else { "blue" }
                $seen = Frame-Color $video 2 $x $y
                Check ($seen -eq $behind) "the panel is not in the video ($seen, behind it $behind)"
            }
        }
        $unfinished = @(Get-ChildItem (Join-Path $data "Recordings in progress") -ErrorAction SilentlyContinue)
        Check ($unfinished.Count -eq 0) "nothing unfinished is left behind"

        Panel-Send "testCapture" "mode:area"
        Panel-Send "showPanel" "recorder"
        Check ([bool](Button-Named $window "Selected area, selected")) "an area can be chosen instead"
        Press $window "Select area"
        $picker = [Native]::Shown("Blankr.Area")
        Check ($picker -ne [IntPtr]::Zero) "the screen is covered to choose an area"
        [Native]::PostMessage($picker, 0x0100, [IntPtr]0x1B, [IntPtr]1) | Out-Null   # Escape
        Check (Wait-For { [Native]::Shown("Blankr.Area") -eq [IntPtr]::Zero } 5) "Escape cancels"
        Check (Wait-For { [Native]::IsWindowVisible($window) } 5) "and the panel comes back"
        Press $window "Select area"
        $picker = [Native]::Shown("Blankr.Area")
        Panel-Send "testCapture" "drag:100,100,740,460"
        Panel-Send "testCapture" "visible"
        $choices = [Native]::Shown("Blankr.AreaBar")
        Check ($choices -ne [IntPtr]::Zero) "a chosen area offers Record and Cancel"
        Raise $picker
        Raise $choices
        Rest 0.5
        Screenshot "recorder-area"
        Check ([Native]::ClassAt(420, 280) -eq "Blankr.Area") "clicks inside the area stay with the picker"
        $before = Videos
        Press $choices "Record"
        Check (Wait-For { [Native]::Shown("Blankr.Indicator") -ne [IntPtr]::Zero } 15) "the area is recorded"
        $indicator = [Native]::Shown("Blankr.Indicator")
        Check ([Native]::Shown("Blankr.Area") -eq [IntPtr]::Zero) "the picker is gone"
        Rest 2.5
        Panel-Send "testCapture" "visible"
        Raise $indicator
        Rest 0.5
        Screenshot "recorder-indicator"
        Press $indicator "Stop"
        $video = New-Video $before
        Check ([bool]$video) "and saved"
        if ($video) {
            $facts = Video-Facts $video
            Check ($facts.Width -eq 640 -and $facts.Height -eq 360) `
                "at the area's size (it is $($facts.Width) x $($facts.Height))"
            if ($RecorderTool) {
                $top = Frame-Color $video 1 0.5 0.05
                $bottom = Frame-Color $video 1 0.5 0.95
                $wanted = if (100 + 0.95 * 360 -gt $screen.Height / 2) { "blue" } else { "red" }
                Check ($top -eq "red" -and $bottom -eq $wanted) "with that part of the screen ($top over $bottom)"
                # Where the panel was before it stepped aside: 700,300 on screen.
                if ($open -and 700 -ge $open.X -and 300 -ge $open.Y) {
                    $seen = Frame-Color $video 1 (600 / 640) (200 / 360)
                    Check ($seen -eq "red") "nothing of the hidden panel is in it ($seen where it was)"
                }
            }
        }
        Panel-Send "testCapture" "mode:whole"

        # A video that can't be saved is kept, to be saved at the next start. A file
        # stands where the Desktop folder was.
        Panel-Send "showPanel" "recorder"
        Press $window "Record"
        Check (Wait-For { [Native]::Shown("Blankr.Indicator") -ne [IntPtr]::Zero } 15) "recording starts again"
        $indicator = [Native]::Shown("Blankr.Indicator")
        Rest 3
        $aside = "$desktopFolder aside"
        Rename-Item $desktopFolder $aside
        try {
            Set-Content $desktopFolder "in the way"
            Press $indicator "Stop"
            Check (Wait-For { [bool](Lines "panel" "recorder: Failed") } 45) "the panel says it couldn't be saved"
            Window-Shot $window "panel-recorder-failed"
            $unfinished = @(Get-ChildItem (Join-Path $data "Recordings in progress") -ErrorAction SilentlyContinue)
            Check ($unfinished.Count -eq 1) "and keeps the recording ($($unfinished.Count) kept)"
            Rest 3
            $measurements.Add("After a video that couldn't be saved: $(Memory $panel)")
        } finally {
            if (Test-Path $desktopFolder -PathType Leaf) { Remove-Item $desktopFolder -Force }
            Rename-Item $aside $desktopFolder
        }

        # Closed again, the panel leaves nothing behind on the screen. Another program
        # records it, so this is what is really shown, not what the panel leaves out.
        if ($RecorderTool -and $open) {
            Check (Wait-For { [Native]::IsWindowVisible($window) } 5) "the panel is back after recording"
            [Native]::PostMessage($window, 0x0100, [IntPtr]0x1B, [IntPtr]1) | Out-Null   # Escape
            Check (Wait-For { -not [Native]::IsWindowVisible($window) } 5) "and closes"
            Rest 1
            Screenshot "recorder-closed"
            $stage = Join-Path $Output "stage"
            & $RecorderTool $stage screen | Out-Null
            $shown = @(Get-ChildItem (Join-Path $stage "Desktop") -Filter *.mp4 -ErrorAction SilentlyContinue)[0].FullName
            foreach ($point in @(@(700, 300), @(700, 600))) {
                $x, $y = $point
                $seen = Frame-Color $shown 1 ($x / $screen.Width) ($y / $screen.Height)
                $behind = if ($y -lt $screen.Height / 2) { "red" } else { "blue" }
                Check ($seen -eq $behind) "nothing is left on screen at $x,$y ($seen)"
            }
            Remove-Item $stage -Recurse -Force
        }
    } catch { Stopped "Screen Recorder" $_ }
    if ($halves) { $halves.Close(); $halves.Dispose() }

    try {
        Write-Host "Audio Recording"
        Panel-Send "showPanel" "recorder"
        Check (Wait-For { [Native]::IsWindowVisible($window) } 5) "the panel is open"
        Press $window "Audio Recording"
        Check (Wait-For { [bool](Button-Named $window "Audio Recording, selected") } 5) "audio recording can be chosen"
        Check (-not (Button-Named $window "Entire screen, selected")) "without the screen's choices"
        Window-Shot $window "panel-recorder-audio"
        $before = Sounds
        $whole = [System.Diagnostics.Stopwatch]::StartNew()
        Press $window "Record"
        Check (Wait-For { [Native]::Shown("Blankr.Indicator") -ne [IntPtr]::Zero } 15) `
            "a recording indicator appears"
        $indicator = [Native]::Shown("Blankr.Indicator")
        Check ([Native]::IsWindowVisible($window)) "and the panel stays open"
        Rest 3
        Panel-Send "testCapture" "show"
        $heard = @(Lines "panel" "recorder show: Recording") | Select-Object -Last 1
        Check ($heard -match "loudest (0\.[1-9]|1\.)") "the level display hears the sound ($heard)"
        Window-Shot $window "panel-recorder-audio-recording"
        $paused = [System.Diagnostics.Stopwatch]::StartNew()
        Press $indicator "Pause"
        Check (Wait-For { [bool](Button-Named $window "Resume") } 5) "pausing shows in the panel too"
        Rest 3
        Window-Shot $window "panel-recorder-audio-paused"
        $paused.Stop()
        Press $window "Resume"
        Check (Wait-For { [bool](Button-Named $indicator "Pause") } 5) "and it can be resumed from there"
        # Closing the panel by clicking away must not stop what is being recorded.
        $away = @(Desktop-Point)
        if ($away.Count -eq 2) {
            [Native]::Click($away[0], $away[1]) | Out-Null
            Check (Wait-For { -not [Native]::IsWindowVisible($window) } 6) "a click away closes the panel while recording"
            Rest 1
            Check ([Native]::Shown("Blankr.Indicator") -ne [IntPtr]::Zero) "but the recording carries on"
            Panel-Send "showPanel" "recorder"
            Check ([bool](Button-Named $window "Stop")) "and the panel shows it still recording"
        } else {
            Note "no bare desktop could be found; closing while recording was not checked"
        }
        Rest 1.5
        $whole.Stop()
        Press $window "Stop"
        $sound = New-Sound $before
        Check ([bool]$sound) "stopping saves a sound file to the Desktop"
        Check (Wait-For { [Native]::Shown("Blankr.Indicator") -eq [IntPtr]::Zero } 10) "the indicator goes away"
        Check (Wait-For { [bool](Button-Named $window "Show in folder") } 10) "the panel says where it was saved"
        Window-Shot $window "panel-recorder-audio-saved"
        if ($sound) {
            $pattern = "^" + [regex]::Escape($ProductName) + " audio \d{4}-\d\d-\d\d at \d\d\.\d\d\.\d\d( \d+)?\.m4a$"
            Check ((Split-Path -Leaf $sound) -cmatch $pattern) "it is named by date and time ($(Split-Path -Leaf $sound))"
            $facts = Video-Facts $sound
            $expected = $whole.Elapsed.TotalSeconds - $paused.Elapsed.TotalSeconds
            Check ($facts.Seconds -gt $expected - 2.5 -and $facts.Seconds -lt $expected + 0.7) `
                "the pause is left out ($($facts.Seconds) s of about $([math]::Round($expected, 1)) s)"
            $measurements.Add("Audio recording: $((Get-Item $sound).Length) bytes for $($facts.Seconds) s")
        }
        # Only sound: the video that couldn't be saved is still kept for the next start.
        $unfinished = @(Get-ChildItem (Join-Path $data "Recordings in progress") -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -match "\.(wav|m4a)$" })
        Check ($unfinished.Count -eq 0) "no unfinished sound is left behind"
        Press $window "Screen Recording"
        Check (Wait-For { [bool](Button-Named $window "Entire screen, selected") } 5) "the screen can be chosen again"
    } catch { Stopped "Audio Recording" $_ }

    try {
        Write-Host "Idle, quitting and starting again"
        Panel-Send "showPanel" "other"
        Panel-Send "testKey" "27,0"   # Escape
        Check (-not [Native]::IsWindowVisible($window)) "Escape closes the panel"
        Rest 5
        Measure-Idle $panel "Tray helper, panel closed"
        Panel-Send "testGlass" "0"
        Panel-Send "testTheme" "light"
        Panel-Send "quitPanel" "update"
        Check ($panel.WaitForExit(10000)) "the helper quits when asked"
        Check ($panel.ExitCode -eq 0) "the helper exits cleanly"
    } catch { Stopped "Idle and quitting" $_ }

    try {
        $before = Videos
        $kept = @(Get-ChildItem (Join-Path $data "Recordings in progress") -ErrorAction SilentlyContinue)
        $panel = Start-Program $panelProgram @("--show", "settings") "panel-restart"
        Check (Wait-For { (Panel-Window) -ne [IntPtr]::Zero }) "the helper starts again"
        $window = Panel-Window
        Rest 1.5
        Check ((Pixel $window 12 12) -eq "255,255,255") "the chosen theme is back after a restart"
        if ($kept.Count -gt 0) {
            $video = New-Video $before
            Check ([bool]$video) "and the video that couldn't be saved is saved now"
            if ($video) { Check ((Video-Facts $video).Seconds -gt 2) "all of it" }
        }
        Panel-Send "testTheme" "system"
        Panel-Send "quitPanel" "update"
        Check ($panel.WaitForExit(10000)) "and quits again"
    } catch { Stopped "Starting again" $_ }

    $halves = $null
    try {
        Write-Host "Recording through quitting and crashes"
        $halves = Open-Halves
        $panel = Start-Program $panelProgram @("--show", "recorder") "panel-recording"
        Check (Wait-For { (Panel-Window) -ne [IntPtr]::Zero }) "the helper starts"
        Rest 1
        $before = Videos
        Panel-Send "testCapture" "record"
        Rest 3
        Panel-Send "quitPanel" "update"
        Check ($panel.WaitForExit(60000)) "the helper quits while recording"
        Check ($panel.ExitCode -eq 0) "cleanly"
        $video = New-Video $before
        Check ([bool]$video) "and saves the recording first"
        if ($video) { Check ((Video-Facts $video).Seconds -gt 2) "all of it" }

        $panel = Start-Program $panelProgram @("--show", "recorder") "panel-crash"
        Check (Wait-For { (Panel-Window) -ne [IntPtr]::Zero }) "the helper starts"
        Rest 1
        $before = Videos
        Panel-Send "testCapture" "record"
        Rest 8
        Stop-Process -Id $panel.Id -Force
        $panel.WaitForExit(10000) | Out-Null
        Check (@(Videos | Where-Object { $_ -notin $before }).Count -eq 0) "a killed recording is not on the Desktop yet"
        $panel = Start-Program $panelProgram @("--show", "recorder") "panel-recover"
        $video = New-Video $before
        Check ([bool]$video) "the next start saves what had been recorded"
        if ($video) {
            $facts = Video-Facts $video
            Check ($facts.Seconds -gt 2) "most of it survived ($($facts.Seconds) s of about 8 s)"
        }
        $window = Panel-Window
        Check (Wait-For { [bool](Button-Named (Panel-Window) "Show in folder") } 10) "and says so"
        Window-Shot (Panel-Window) "panel-recorder-recovered"
        Panel-Send "testCapture" "kind:audio"
        $before = Sounds
        Panel-Send "testCapture" "record"
        Rest 6
        Stop-Process -Id $panel.Id -Force
        $panel.WaitForExit(10000) | Out-Null
        Check (@(Sounds | Where-Object { $_ -notin $before }).Count -eq 0) "killed sound is not on the Desktop yet"
        $panel = Start-Program $panelProgram @("--show", "recorder") "panel-audio-recover"
        $sound = New-Sound $before
        Check ([bool]$sound) "the next start saves what had been heard"
        if ($sound) {
            $facts = Video-Facts $sound
            Check ($facts.Seconds -gt 2) "most of it survived ($($facts.Seconds) s of about 6 s)"
        }
        Panel-Send "testCapture" "record"
        Rest 4
        Panel-Send "quitPanel" "update"
        Check ($panel.WaitForExit(60000)) "the helper quits while recording sound"
        Check ($panel.ExitCode -eq 0) "cleanly"
        Check (Wait-For { @(Sounds | Where-Object { $_ -notin $before }).Count -eq 2 } 5) "and saves that sound first"

        # As when Windows doesn't allow the microphone.
        $env:BLANKR_TEST_MICROPHONE = "denied"
        try {
            $panel = Start-Program $panelProgram @("--show", "recorder") "panel-audio-denied"
            Check (Wait-For { (Panel-Window) -ne [IntPtr]::Zero }) "the helper starts"
            Rest 1
            $before = Sounds
            Panel-Send "testCapture" "record"
            Check (Wait-For { [bool](Button-Named (Panel-Window) "Open Settings") } 10) `
                "a refused microphone is explained"
            Window-Shot (Panel-Window) "panel-recorder-denied"
            Check (@(Sounds | Where-Object { $_ -notin $before }).Count -eq 0) "and nothing is saved"
            $unfinished = @(Get-ChildItem (Join-Path $data "Recordings in progress") -ErrorAction SilentlyContinue)
            Check ($unfinished.Count -eq 0) "or left behind"
            Panel-Send "testCapture" "kind:screen"
            Panel-Send "quitPanel" "update"
            Check ($panel.WaitForExit(10000)) "and the helper quits"
        } finally { Remove-Item Env:\BLANKR_TEST_MICROPHONE }
    } catch { Stopped "Recording through quitting and crashes" $_ }
    if ($halves) { $halves.Close(); $halves.Dispose() }

    if (-not $PanelOnly) {
        $markdown = Join-Path $work "readme.md"
        "# Smoke test`n`nSome **bold** text, a [link](other.py) and code:`n`n``````python`nprint('hi')`n``````" |
            Set-Content $markdown
        $python = Join-Path $work "other.py"
        "def greet(name):`n    # a comment`n    return f'hello {name}'" | Set-Content $python
        $plain = Join-Path $work "plain.txt"
        "Plain note.`n- [ ] something to do" | Set-Content $plain

        function Open-Editor([string[]] $files, [string] $log) {
            $process = Start-Program "blankr.exe" $files $log
            Check (Wait-For { $process.Refresh(); $process.MainWindowHandle -ne [IntPtr]::Zero }) "the editor opens"
            Rest 1.5
            $process.Refresh()
            $process
        }

        function Close-Editor($process) {
            $quit = Start-Program "blankr.exe" @("--quit") "editor-quit"
            Check ($quit.WaitForExit(15000)) "--quit returns"
            Check ($process.WaitForExit(10000)) "the editor closes when asked"
            Check ($process.ExitCode -eq 0) "the editor exits cleanly"
        }

        # Empty places of the editor window as it is now.
        function Editor-Places([IntPtr] $main) {
            $inside = Inside $main
            $s = Scale $main
            $beside = $inside.Width - 44 * $s
            $places = [ordered]@{
                "title bar" = @(($inside.X + $inside.Width / 2), ($inside.Y + 16 * $s))
                "tab bar" = @(($inside.X + $inside.Width - 70 * $s), ($inside.Y + 35 * $s))
                "tool bar" = @(($inside.X + $inside.Width - 4 * $s), ($inside.Y + $inside.Height * 0.55))
            }
            $text = Parts $main | Where-Object { $_.Class -eq "RICHEDIT50W" } | Select-Object -First 1
            if ($text) {
                $places["writing area"] = @((($text.Area.Left + $text.Area.Right) / 2), ($text.Area.Bottom - 40 * $s))
            } else {
                $places["preview"] = @(($inside.X + $beside / 2), ($inside.Y + $inside.Height - 60 * $s))
            }
            $places
        }

        # How many sampled points of the writing area stand out clearly from its first
        # one, as seen on screen (a web view does not draw into PrintWindow): 0 is blank.
        function Drawn([IntPtr] $main) {
            $inside = Inside $main
            $s = Scale $main
            $width = [int]($inside.Width - 110 * $s); $height = [int]($inside.Height - 130 * $s)
            $picture = [System.Drawing.Bitmap]::new($width, $height)
            $graphics = [System.Drawing.Graphics]::FromImage($picture)
            $graphics.CopyFromScreen([int]($inside.X + 20), [int]($inside.Y + 85 * $s), 0, 0, $picture.Size)
            $first = $picture.GetPixel(0, 0)
            $count = 0
            for ($y = 0; $y -lt $height; $y += 3) {
                for ($x = 0; $x -lt $width; $x += 3) {
                    $color = $picture.GetPixel($x, $y)
                    if ([math]::Abs($color.G - $first.G) -gt 60) { $count++ }
                }
            }
            $graphics.Dispose(); $picture.Dispose()
            $count
        }

        try {
            Write-Host "Editor"
            '{ "runInBackground": true, "glassTransparency": 60, "appearance": "system" }' |
                Set-Content (Join-Path $data "settings.json")
            Set-Personal "AppsUseLightTheme" 0
            $editor = Open-Editor @("`"$python`"", "`"$markdown`"") "editor"
            $main = $editor.MainWindowHandle
            $s = Scale $main
            # The editor can be too busy starting the preview to answer at once.
            Check (Wait-For { [Native]::TextOf($main) -ceq "blankr." }) `
                "the window is titled blankr. (it says '$([Native]::TextOf($main))')"
            $screen = [System.Windows.Forms.Screen]::PrimaryScreen.WorkingArea
            $size = Window-Area $main
            $wide = [math]::Min([math]::Round(600 * $s), $screen.Width)
            $high = [math]::Min([math]::Round(600 * $s), $screen.Height)
            Check ([math]::Abs($size.Width - $wide) -le 1 -and [math]::Abs($size.Height - $high) -le 1) `
                "it first opens compact and square ($($size.Width) x $($size.Height))"
            $backdrop = Open-Backdrop $main "Gray"
            $waited = [System.Diagnostics.Stopwatch]::StartNew()
            $rendered = Wait-For { (Drawn $main) -gt 50 } 40
            Check $rendered "the Markdown preview is drawn over glass"
            $measurements.Add("Markdown preview drawn after $([int]$waited.Elapsed.TotalMilliseconds) ms")
            Screenshot "editor-markdown"
            if (-not $rendered) {
                # Tells a slow or broken web view apart from one that glass hides.
                Editor-Send "lookFromPanel" "system:0"
                Rest 3
                Note "solid window: $(Drawn $main) points drawn"
                Note "web view processes: $(@(Get-Process msedgewebview2 -ErrorAction SilentlyContinue).Count)"
                Screenshot "editor-markdown-solid"
                Editor-Send "lookFromPanel" "system:60"
            }
            Close-Backdrop $backdrop $main

            foreach ($name in "Minimize", "Maximize", "Close") {
                Check ([bool](Button-Named $main $name)) "the title bar has a $name button"
            }
            function Hit([int] $x, [int] $y) { [Native]::Ask($main, 0x0084, 0, ($y * 65536) + $x) }
            Raise $main
            foreach ($expected in @(@("Minimize", 8), @("Maximize", 9), @("Close", 20))) {
                $button = Button-Named $main $expected[0]
                if ($button) {
                    $found = Hit (($button.Area.Left + $button.Area.Right) / 2) (($button.Area.Top + $button.Area.Bottom) / 2)
                    Check ($found -eq $expected[1]) "Windows knows where $($expected[0]) is (hit test $found)"
                }
            }
            $inside = Inside $main
            $found = Hit ($inside.X + $inside.Width / 2) ($inside.Y + 16 * $s)
            Check ($found -eq 2) "the title bar drags the window (hit test $found)"
            $found = Hit ($inside.X + $inside.Width / 2) ($inside.Y + 1)
            Check ($found -eq 12) "the top edge resizes it (hit test $found)"
            Lower $main
            Report-Material (Check-Glass $main (Editor-Places $main) "editor-markdown-dark") "Editor"

            $second = Start-Program "blankr.exe" @("`"$plain`"") "editor-second"
            Check ($second.WaitForExit(10000)) "a second copy hands its file over and leaves"
            Rest 2
            Screenshot "editor-note-dark-glass"
            $measurements.Add("Editor with three tabs: $(Memory $editor)")
        } catch { Stopped "Editor" $_ }

        try {
            Write-Host "Find and replace"
            Press $main "Tab plain"
            $text = [Native]::Child($main, "RICHEDIT50W")
            function Box { [Native]::FindWindowEx([IntPtr]::Zero, [IntPtr]::Zero, "#32770", "Replace") }
            # The box's fields and buttons, by the numbers Windows gives them.
            function Fill([string] $find, [string] $replace) {
                [Native]::SetText([Native]::GetDlgItem((Box), 0x480), $find)
                [Native]::SetText([Native]::GetDlgItem((Box), 0x481), $replace)
            }
            function Choose([int] $id) {
                [Native]::PostMessage((Box), 0x0111, [IntPtr]$id, [Native]::GetDlgItem((Box), $id)) | Out-Null
                Rest 1
            }
            Editor-Send "testReplace"
            Check (Wait-For { (Box) -ne [IntPtr]::Zero } 5) "the Replace box opens"
            Fill "note" "page"
            Choose 0x401   # Replace All
            Check ([Native]::TextOf($text) -clike "Plain page.*") "Replace All changes the note"
            Press $main "Tab other.py"
            Fill "greet" "gone"
            Choose 0x401
            Choose 0x400   # Replace
            Choose 0x400
            Check ([Native]::TextOf($text) -clike "def greet*") "a locked file is left alone"
            Press $main "Tab plain"
            Fill "page" "note"
            Choose 0x400   # Finds the word.
            Choose 0x400   # Replaces it.
            Check ([Native]::TextOf($text) -clike "Plain note.*") "Replace changes one match at a time"
            Choose 2       # Close
            Check (Wait-For { (Box) -eq [IntPtr]::Zero } 5) "and the box closes"
        } catch { Stopped "Find and replace" $_ }

        try {
            Write-Host "Glass in the editor"
            Check-Glass $main (Editor-Places $main) "editor-note-dark" | Out-Null
            Editor-Send "testTheme" "light"
            Check-Glass $main (Editor-Places $main) "editor-note-light" | Out-Null
            Press $main "Tab other.py"
            Press $main "Show line numbers"
            Rest 1
            $s = Scale $main
            $inside = Inside $main
            $places = Editor-Places $main
            $text = Parts $main | Where-Object { $_.Class -eq "RICHEDIT50W" } | Select-Object -First 1
            $places["line numbers"] = @(($text.Area.Left - 4 * $s), ($text.Area.Bottom - 40 * $s))
            $places["status bar"] = @(($inside.X + ($inside.Width - 44 * $s) * 0.6), ($inside.Y + $inside.Height - 8 * $s))
            Check-Glass $main $places "editor-code-light" | Out-Null
            Editor-Send "testTheme" "dark"
            Check-Glass $main $places "editor-code-dark" | Out-Null
            Editor-Send "testGlass" "0"
            Raise $main
            Rest 1
            Check-Solid $places "0,0,0" "the solid code view is pure black throughout"
            Editor-Send "testTheme" "light"
            Rest 1
            Check-Solid $places "255,255,255" "and pure white in light"
            Press $main "Hide line numbers"
            Lower $main
            Editor-Send "testTheme" "system"
        } catch { Stopped "Glass in the editor" $_ }

        try {
            Write-Host "Editor themes"
            Editor-Send "testGlass" "0"
            Check (Wait-For { (Window "Blankr.Messages" "$testId.panel") -ne [IntPtr]::Zero }) `
                "the editor starts the tray helper"
            foreach ($tab in "Tab readme.md", "Tab plain") {
                Press $main $tab
                Rest 2
                Raise $main
                $places = Editor-Places $main
                $short = $tab.Substring(4)
                foreach ($case in @(
                        @{ Windows = 0; Theme = "light"; Color = "255,255,255"; What = "Light while Windows is dark" },
                        @{ Windows = 0; Theme = "dark"; Color = "0,0,0"; What = "Dark while Windows is dark" },
                        @{ Windows = 0; Theme = "system"; Color = "0,0,0"; What = "System on a dark Windows" },
                        @{ Windows = 1; Theme = "dark"; Color = "0,0,0"; What = "Dark while Windows is light" },
                        @{ Windows = 1; Theme = "light"; Color = "255,255,255"; What = "Light while Windows is light" },
                        @{ Windows = 1; Theme = "system"; Color = "255,255,255"; What = "System on a light Windows" })) {
                    Set-Personal "AppsUseLightTheme" $case.Windows
                    Editor-Send "testTheme" $case.Theme
                    Check ((Settings).appearance -eq $case.Theme) "the editor saves the theme ($($case.Theme))"
                    Rest 1.5
                    Check-Solid $places $case.Color "$($case.What): $short is solid $($case.Color)"
                    Screenshot "editor-$short-windows$($case.Windows)-$($case.Theme)"
                }
                Lower $main
            }
            # Windows is light here, and both programs follow it.
            Panel-Send "testTheme" "dark"
            Raise $main
            Rest 1
            Check-Solid (Editor-Places $main) "0,0,0" "a theme chosen in the panel reaches the editor"
            Lower $main
            Editor-Send "testTheme" "light"
            Panel-Send "showPanel" "settings"
            $window = Panel-Window
            Check ((Pixel $window 12 12) -eq "255,255,255") "a theme chosen in the editor reaches the panel"
            Panel-Send "testKey" "87,1"   # Ctrl+W closes the panel.
            Set-Personal "AppsUseLightTheme" 0
            Editor-Send "testTheme" "system"
            Raise $main
            Rest 1
            Check-Solid (Editor-Places $main) "0,0,0" "the open editor follows Windows back to pure black"
            Screenshot "editor-note-dark"
            Press $main "Appearance: System, Light or Dark"
            Check (Wait-For { [Native]::Shown("#32768") -ne [IntPtr]::Zero } 5) "the appearance button opens a menu"
            Screenshot "editor-appearance-menu"
            [Native]::Ask($main, 0x001F, 0, 0) | Out-Null   # Closes the menu.
            Check (Wait-For { [Native]::Shown("#32768") -eq [IntPtr]::Zero } 5) "and the menu closes"
            Lower $main
        } catch { Stopped "Editor themes" $_ }

        try {
            Write-Host "Editor window"
            Editor-Send "testTheme" "light"
            [Native]::SetWindowPos($main, [IntPtr]::Zero, 60, 40, 700, 560, 0x14) | Out-Null
            Rest 1
            Close-Editor $editor
            $editor = Open-Editor @() "editor-restart"
            $main = $editor.MainWindowHandle
            $size = Window-Area $main
            Check ($size.X -eq 60 -and $size.Y -eq 40 -and $size.Width -eq 700 -and $size.Height -eq 560) `
                "its place and size are back after a restart ($($size.X),$($size.Y) $($size.Width) x $($size.Height))"
            Raise $main
            Rest 1
            Check-Solid (Editor-Places $main) "255,255,255" "and so is the chosen theme"
            Lower $main
            Editor-Send "testTheme" "system"

            $s = Scale $main
            [Native]::SetWindowPos($main, [IntPtr]::Zero, 0, 0, 100, 100, 0x16) | Out-Null
            Rest 1
            $size = Window-Area $main
            Check ([math]::Abs($size.Width - 460 * $s) -le 1 -and [math]::Abs($size.Height - 420 * $s) -le 1) `
                "it can't be made smaller than 460 x 420 ($($size.Width) x $($size.Height))"
            Press $main "Tab plain"
            $inside = Inside $main
            foreach ($name in "Minimize", "Close", "New tab", "Bold", "Quick Notes & Clipboard",
                    "Appearance: System, Light or Dark", "About blankr.") {
                $button = Button-Named $main $name
                Check ($button -and $button.Area.Left -ge $inside.X -and $button.Area.Top -ge $inside.Y -and
                    $button.Area.Right -le $inside.X + $inside.Width -and
                    $button.Area.Bottom -le $inside.Y + $inside.Height) "at its smallest, '$name' is in view"
            }
            Raise $main
            Rest 0.5
            Screenshot "editor-smallest"
            Press $main "Tab readme.md"
            Rest 1.5
            Screenshot "editor-smallest-markdown"
            Press $main "Tab plain"
            Lower $main

            $before = Window-Area $main
            $text = [Native]::Child($main, "RICHEDIT50W")
            [Native]::PostMessage($text, 0x0100, [IntPtr]0x7A, [IntPtr]1) | Out-Null   # F11
            $whole = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
            Check (Wait-For {
                    $now = Window-Area $main
                    $now.X -eq 0 -and $now.Y -eq 0 -and $now.Width -eq $whole.Width -and $now.Height -eq $whole.Height
                } 5) "F11 fills the screen"
            Rest 1
            Check (-not (Button-Named $main "Close")) "full screen has no title bar"
            Screenshot "editor-full-screen"
            [Native]::PostMessage($text, 0x0100, [IntPtr]0x7A, [IntPtr]1) | Out-Null
            Check (Wait-For {
                    $now = Window-Area $main
                    $now.Width -eq $before.Width -and $now.Height -eq $before.Height
                } 5) "F11 again brings the window back"
            Check ([bool](Button-Named $main "Close")) "with its title bar"

            [Native]::SetWindowPos($main, [IntPtr]::Zero, 60, 40, 700, 560, 0x14) | Out-Null
            Press $main "Maximize"
            Check (Wait-For { [Native]::IsZoomed($main) } 5) "the Maximize button maximizes"
            Check ([bool](Button-Named $main "Restore")) "and turns into Restore"
            Raise $main
            Rest 0.5
            Screenshot "editor-maximized"
            Lower $main
            Close-Editor $editor
            $editor = Open-Editor @() "editor-maximized"
            $main = $editor.MainWindowHandle
            Check ([Native]::IsZoomed($main)) "maximized is back after a restart"
            Press $main "Restore"
            $size = Window-Area $main
            Check ($size.Width -eq 700 -and $size.Height -eq 560) `
                "restoring returns to the earlier size ($($size.Width) x $($size.Height))"
            Press $main "Minimize"
            Check (Wait-For { [Native]::IsIconic($main) } 5) "the Minimize button minimizes"
            [Native]::ShowWindow($main, 9) | Out-Null
            Check (Wait-For { -not [Native]::IsIconic($main) } 5) "and the window comes back"
            Rest 3
            Measure-Idle $editor "Editor, nothing happening"
            Press $main "Close"
            Check ($editor.WaitForExit(10000)) "the Close button closes the editor"
            Check ($editor.ExitCode -eq 0) "which exits cleanly"
            $editor = Open-Editor @() "editor-last"
            Close-Editor $editor
            Check (Test-Path (Join-Path $data "session.json")) "the session is saved"
        } catch { Stopped "Editor window" $_ }
    }
    if (-not $installedDataBefore) {
        Check (-not (Test-Path $installedData)) "the test copy left %APPDATA%\$DataFolder alone"
    }
}
finally {
    Set-Personal "AppsUseLightTheme" $themeBefore
    Set-Personal "EnableTransparency" $effectsBefore
    if ($pretend -ne [IntPtr]::Zero) { [Native]::DestroyWindow($pretend) | Out-Null }
    # Including a helper the editor started.
    Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith($programs) } |
        Stop-Process -Force -ErrorAction SilentlyContinue
    $panics = Get-ChildItem $Output -Filter *.err.txt | Select-String -Pattern "panicked"
    Check (-not $panics) "nothing crashed"
    Get-ChildItem $Output -Filter *.err.txt | Where-Object Length | ForEach-Object {
        Write-Host "--- $($_.Name)"
        # Readings come every two seconds; the checks above already looked at them.
        Get-Content $_.FullName | Where-Object { $_ -notlike "system reading*" }
    }
    $measurements | Set-Content (Join-Path $Output "measurements.txt")
    $measurements | ForEach-Object { Write-Host $_ }
}

if ($failures.Count) {
    Write-Host "$($failures.Count) check(s) failed:"
    $failures | ForEach-Object { Write-Host "  $_" }
    exit 1
}
Write-Host "All checks passed."
