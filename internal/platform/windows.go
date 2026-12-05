package platform

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"unicode/utf16"
	"unsafe"
)

const (
	cfUnicodeText = 13
	gmemMoveable  = 0x0002
)

// AttachParentConsole attaches to the parent terminal so a windowsgui
// build can still print help and CLI output. No-op without a parent
// console (for example when an MCP host pipes stdio).
func AttachParentConsole() {
	proc := syscall.NewLazyDLL("kernel32.dll").NewProc("AttachConsole")
	r, _, _ := proc.Call(^uintptr(0) /* ATTACH_PARENT_PROCESS */)
	if r == 0 {
		return
	}
	if out, err := os.OpenFile("CONOUT$", os.O_WRONLY, 0); err == nil {
		os.Stdout = out
		os.Stderr = out
	}
	if in, err := os.OpenFile("CONIN$", os.O_RDONLY, 0); err == nil {
		os.Stdin = in
	}
}

func HiddenCommand(name string, args ...string) *exec.Cmd {
	cmd := exec.Command(name, args...)
	cmd.SysProcAttr = &syscall.SysProcAttr{HideWindow: true}
	return cmd
}

func IsProcessRunning(processName string) bool {
	output, err := HiddenCommand("tasklist", "/FI", "IMAGENAME eq "+processName, "/NH").Output()
	if err != nil {
		return false
	}
	return strings.Contains(strings.ToLower(string(output)), strings.ToLower(processName))
}

func StopProcessTree(cmd *exec.Cmd) error {
	if cmd == nil || cmd.Process == nil {
		return nil
	}
	return HiddenCommand("taskkill", "/PID", strconv.Itoa(cmd.Process.Pid), "/T", "/F").Run()
}

func LogFilePath() string {
	baseDir := os.Getenv("LOCALAPPDATA")
	if baseDir == "" {
		return ""
	}
	return filepath.Join(baseDir, "Gojo", "gojo.log")
}

// OpenWithShell opens a file or folder with the default Windows shell handler.
func OpenWithShell(target string) error {
	if target == "" {
		return fmt.Errorf("empty target path")
	}
	return HiddenCommand("cmd.exe", "/c", "start", "", target).Start()
}

// SetClipboardText writes UTF-16 text to the Windows clipboard using Win32 APIs.
func SetClipboardText(text string) error {
	user32 := syscall.NewLazyDLL("user32.dll")
	kernel32 := syscall.NewLazyDLL("kernel32.dll")

	openClipboard := user32.NewProc("OpenClipboard")
	emptyClipboard := user32.NewProc("EmptyClipboard")
	setClipboardData := user32.NewProc("SetClipboardData")
	closeClipboard := user32.NewProc("CloseClipboard")

	globalAlloc := kernel32.NewProc("GlobalAlloc")
	globalLock := kernel32.NewProc("GlobalLock")
	globalUnlock := kernel32.NewProc("GlobalUnlock")
	globalFree := kernel32.NewProc("GlobalFree")
	rtlMoveMemory := kernel32.NewProc("RtlMoveMemory")

	r, _, err := openClipboard.Call(0)
	if r == 0 {
		return fmt.Errorf("OpenClipboard failed: %w", err)
	}
	defer closeClipboard.Call()

	_, _, _ = emptyClipboard.Call()

	u16 := utf16.Encode([]rune(text + "\x00"))
	byteLen := uintptr(len(u16) * 2)

	hMem, _, err := globalAlloc.Call(gmemMoveable, byteLen)
	if hMem == 0 {
		return fmt.Errorf("GlobalAlloc failed: %w", err)
	}

	ptr, _, err := globalLock.Call(hMem)
	if ptr == 0 {
		_, _, _ = globalFree.Call(hMem)
		return fmt.Errorf("GlobalLock failed: %w", err)
	}

	_, _, _ = rtlMoveMemory.Call(ptr, uintptr(unsafe.Pointer(&u16[0])), byteLen)
	_, _, _ = globalUnlock.Call(hMem)

	res, _, err := setClipboardData.Call(cfUnicodeText, hMem)
	if res == 0 {
		_, _, _ = globalFree.Call(hMem)
		return fmt.Errorf("SetClipboardData failed: %w", err)
	}
	return nil
}
