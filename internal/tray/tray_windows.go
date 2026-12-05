//go:build windows

package tray

import (
	"os"
	"path/filepath"
	"runtime"
	"sync"
	"syscall"
	"unicode/utf16"
	"unsafe"

	"github.com/velumix/gojo/internal/platform"
	"github.com/velumix/gojo/internal/setup"
)

const (
	wmApp             = 0x8000
	wmTrayCallback    = wmApp + 1
	wmUpdateTooltip   = wmApp + 2
	wmDestroy         = 0x0002
	wmClose           = 0x0010
	wmCommand         = 0x0111
	wmRButtonUp       = 0x0205
	wmLButtonDblClk   = 0x0203
	wmContextMenu     = 0x007B

	nimAdd    = 0x00000000
	nimModify = 0x00000001
	nimDelete = 0x00000002

	nifMessage = 0x00000001
	nifIcon    = 0x00000002
	nifTip     = 0x00000004

	mfString     = 0x00000000
	mfGrayed     = 0x00000001
	mfDisabled   = 0x00000002
	mfSeparator  = 0x00000800
	tpmRightBtn  = 0x0002
	tpmBottomAln = 0x0020

	idiApplication = 32512

	menuIDStatus      = 1001
	menuIDCopyConfig  = 1002
	menuIDOpenLog     = 1003
	menuIDOpenFolder  = 1004
	menuIDCheckUpdate = 1005
	menuIDQuit        = 1006
)

var (
	user32   = syscall.NewLazyDLL("user32.dll")
	shell32  = syscall.NewLazyDLL("shell32.dll")
	kernel32 = syscall.NewLazyDLL("kernel32.dll")

	procGetModuleHandleW   = kernel32.NewProc("GetModuleHandleW")
	procRegisterClassExW   = user32.NewProc("RegisterClassExW")
	procCreateWindowExW    = user32.NewProc("CreateWindowExW")
	procDefWindowProcW     = user32.NewProc("DefWindowProcW")
	procDestroyWindow      = user32.NewProc("DestroyWindow")
	procPostQuitMessage    = user32.NewProc("PostQuitMessage")
	procPostMessageW       = user32.NewProc("PostMessageW")
	procGetMessageW        = user32.NewProc("GetMessageW")
	procTranslateMessage   = user32.NewProc("TranslateMessage")
	procDispatchMessageW   = user32.NewProc("DispatchMessageW")
	procLoadIconW          = user32.NewProc("LoadIconW")
	procCreatePopupMenu    = user32.NewProc("CreatePopupMenu")
	procAppendMenuW        = user32.NewProc("AppendMenuW")
	procDestroyMenu        = user32.NewProc("DestroyMenu")
	procTrackPopupMenu     = user32.NewProc("TrackPopupMenu")
	procSetForegroundWin   = user32.NewProc("SetForegroundWindow")
	procGetCursorPos       = user32.NewProc("GetCursorPos")
	procExtractIconW       = shell32.NewProc("ExtractIconW")
	procShellNotifyIconW   = shell32.NewProc("Shell_NotifyIconW")
)

type wndClassExW struct {
	cbSize        uint32
	style         uint32
	lpfnWndProc   uintptr
	cbClsExtra    int32
	cbWndExtra    int32
	hInstance     uintptr
	hIcon         uintptr
	hCursor       uintptr
	hbrBackground uintptr
	lpszMenuName  *uint16
	lpszClassName *uint16
	hIconSm       uintptr
}

type point struct {
	x int32
	y int32
}

type msg struct {
	hwnd    uintptr
	message uint32
	wParam  uintptr
	lParam  uintptr
	time    uint32
	pt      point
}

type notifyIconDataW struct {
	cbSize           uint32
	hWnd             uintptr
	uID              uint32
	uFlags           uint32
	uCallbackMessage uint32
	hIcon            uintptr
	szTip            [128]uint16
	dwState          uint32
	dwStateMask      uint32
	szInfo           [256]uint16
	uVersion         uint32
	szInfoTitle      [64]uint16
	dwInfoFlags      uint32
	guidItem         [16]byte
	hBalloonIcon     uintptr
}

type Icon struct {
	mu            sync.Mutex
	hwnd          uintptr
	hIcon         uintptr
	status        string
	onQuit        func()
	onCheckUpdate func()
	done          chan struct{}
	closed        bool
}

var (
	activeMu   sync.Mutex
	activeTray *Icon
)

// Start launches a native Windows system tray icon on a dedicated UI thread.
func Start(initialStatus string, onQuit func(), onCheckUpdate func()) *Icon {
	ic := &Icon{
		status:        initialStatus,
		onQuit:        onQuit,
		onCheckUpdate: onCheckUpdate,
		done:          make(chan struct{}),
	}
	ready := make(chan struct{})

	go func() {
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		defer close(ic.done)

		activeMu.Lock()
		activeTray = ic
		activeMu.Unlock()
		defer func() {
			activeMu.Lock()
			if activeTray == ic {
				activeTray = nil
			}
			activeMu.Unlock()
		}()

		hInst, _, _ := procGetModuleHandleW.Call(0)
		className, _ := syscall.UTF16PtrFromString("GojoTrayWindowClass")
		windowTitle, _ := syscall.UTF16PtrFromString("Gojo Watcher")

		wc := wndClassExW{
			cbSize:        uint32(unsafe.Sizeof(wndClassExW{})),
			lpfnWndProc:   syscall.NewCallback(trayWndProc),
			hInstance:     hInst,
			lpszClassName: className,
		}
		_, _, _ = procRegisterClassExW.Call(uintptr(unsafe.Pointer(&wc)))

		hwnd, _, _ := procCreateWindowExW.Call(
			0,
			uintptr(unsafe.Pointer(className)),
			uintptr(unsafe.Pointer(windowTitle)),
			0,
			0, 0, 0, 0,
			0, 0, hInst, 0,
		)
		if hwnd == 0 {
			close(ready)
			return
		}

		hIcon := loadExeIcon(hInst)
		ic.mu.Lock()
		ic.hwnd = hwnd
		ic.hIcon = hIcon
		ic.mu.Unlock()

		ic.addOrModify(nimAdd)
		close(ready)

		var m msg
		for {
			ret, _, _ := procGetMessageW.Call(uintptr(unsafe.Pointer(&m)), 0, 0, 0)
			if int32(ret) <= 0 {
				break
			}
			_, _, _ = procTranslateMessage.Call(uintptr(unsafe.Pointer(&m)))
			_, _, _ = procDispatchMessageW.Call(uintptr(unsafe.Pointer(&m)))
		}
		ic.removeIcon()
	}()

	<-ready
	return ic
}

func (ic *Icon) SetStatus(status string) {
	if ic == nil {
		return
	}
	ic.mu.Lock()
	ic.status = status
	hwnd := ic.hwnd
	closed := ic.closed
	ic.mu.Unlock()

	if hwnd != 0 && !closed {
		_, _, _ = procPostMessageW.Call(hwnd, wmUpdateTooltip, 0, 0)
	}
}

func (ic *Icon) Close() {
	if ic == nil {
		return
	}
	ic.mu.Lock()
	if ic.closed {
		ic.mu.Unlock()
		return
	}
	ic.closed = true
	hwnd := ic.hwnd
	ic.mu.Unlock()

	if hwnd != 0 {
		_, _, _ = procPostMessageW.Call(hwnd, wmClose, 0, 0)
	}
	<-ic.done
}

func (ic *Icon) addOrModify(action uintptr) {
	ic.mu.Lock()
	hwnd := ic.hwnd
	hIcon := ic.hIcon
	status := ic.status
	ic.mu.Unlock()

	if hwnd == 0 {
		return
	}
	var nid notifyIconDataW
	nid.cbSize = uint32(unsafe.Sizeof(nid))
	nid.hWnd = hwnd
	nid.uID = 1
	nid.uFlags = nifMessage | nifIcon | nifTip
	nid.uCallbackMessage = wmTrayCallback
	nid.hIcon = hIcon
	tip := "Gojo — " + status
	copyUTF16(nid.szTip[:], tip)

	_, _, _ = procShellNotifyIconW.Call(action, uintptr(unsafe.Pointer(&nid)))
}

func (ic *Icon) removeIcon() {
	ic.mu.Lock()
	hwnd := ic.hwnd
	ic.mu.Unlock()
	if hwnd == 0 {
		return
	}
	var nid notifyIconDataW
	nid.cbSize = uint32(unsafe.Sizeof(nid))
	nid.hWnd = hwnd
	nid.uID = 1
	_, _, _ = procShellNotifyIconW.Call(nimDelete, uintptr(unsafe.Pointer(&nid)))
}

func (ic *Icon) showContextMenu(hwnd uintptr) {
	menu, _, _ := procCreatePopupMenu.Call()
	if menu == 0 {
		return
	}
	defer procDestroyMenu.Call(menu)

	ic.mu.Lock()
	status := ic.status
	ic.mu.Unlock()

	appendItem := func(flags uintptr, id uintptr, label string) {
		var ptr uintptr
		if label != "" {
			u, _ := syscall.UTF16PtrFromString(label)
			ptr = uintptr(unsafe.Pointer(u))
		}
		_, _, _ = procAppendMenuW.Call(menu, flags, id, ptr)
	}

	appendItem(mfString|mfGrayed|mfDisabled, menuIDStatus, "Gojo: "+status)
	appendItem(mfSeparator, 0, "")
	appendItem(mfString, menuIDCopyConfig, "Copy MCP Config JSON")
	appendItem(mfString, menuIDOpenLog, "Open Log File")
	appendItem(mfString, menuIDOpenFolder, "Open Gojo Folder")
	if ic.onCheckUpdate != nil {
		appendItem(mfString, menuIDCheckUpdate, "Check for Updates")
	}
	appendItem(mfSeparator, 0, "")
	appendItem(mfString, menuIDQuit, "Quit Gojo")

	var pt point
	_, _, _ = procGetCursorPos.Call(uintptr(unsafe.Pointer(&pt)))
	_, _, _ = procSetForegroundWin.Call(hwnd)
	_, _, _ = procTrackPopupMenu.Call(menu, tpmRightBtn|tpmBottomAln, uintptr(pt.x), uintptr(pt.y), 0, hwnd, 0)
}

func trayWndProc(hwnd uintptr, message uint32, wParam, lParam uintptr) uintptr {
	activeMu.Lock()
	ic := activeTray
	activeMu.Unlock()

	switch message {
	case wmUpdateTooltip:
		if ic != nil {
			ic.addOrModify(nimModify)
		}
		return 0
	case wmTrayCallback:
		if ic != nil {
			switch lParam {
			case wmRButtonUp, wmContextMenu:
				ic.showContextMenu(hwnd)
			case wmLButtonDblClk:
				if logPath := platform.LogFilePath(); logPath != "" {
					_ = platform.OpenWithShell(logPath)
				}
			}
		}
		return 0
	case wmCommand:
		cmdID := wParam & 0xFFFF
		switch cmdID {
		case menuIDCopyConfig:
			if exe, err := os.Executable(); err == nil {
				_ = platform.SetClipboardText(setup.MCPConfigSnippet(exe))
			}
		case menuIDOpenLog:
			if logPath := platform.LogFilePath(); logPath != "" {
				_ = platform.OpenWithShell(logPath)
			}
		case menuIDOpenFolder:
			if exe, err := os.Executable(); err == nil {
				_ = platform.OpenWithShell(filepath.Dir(exe))
			}
		case menuIDCheckUpdate:
			if ic != nil && ic.onCheckUpdate != nil {
				ic.onCheckUpdate()
			}
		case menuIDQuit:
			if ic != nil && ic.onQuit != nil {
				ic.onQuit()
			}
			_, _, _ = procDestroyWindow.Call(hwnd)
		}
		return 0
	case wmClose:
		_, _, _ = procDestroyWindow.Call(hwnd)
		return 0
	case wmDestroy:
		_, _, _ = procPostQuitMessage.Call(0)
		return 0
	}
	ret, _, _ := procDefWindowProcW.Call(hwnd, uintptr(message), wParam, lParam)
	return ret
}

func loadExeIcon(hInst uintptr) uintptr {
	if exe, err := os.Executable(); err == nil {
		if ptr, err := syscall.UTF16PtrFromString(exe); err == nil {
			hIcon, _, _ := procExtractIconW.Call(hInst, uintptr(unsafe.Pointer(ptr)), 0)
			if hIcon > 1 {
				return hIcon
			}
		}
	}
	fallback, _, _ := procLoadIconW.Call(0, idiApplication)
	return fallback
}

func copyUTF16(dst []uint16, s string) {
	encoded := utf16.Encode([]rune(s))
	maxLen := len(dst) - 1
	if len(encoded) > maxLen {
		encoded = encoded[:maxLen]
	}
	copy(dst, encoded)
	dst[len(encoded)] = 0
}
