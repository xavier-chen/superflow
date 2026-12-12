package main

import (
	"debug/macho"
	"encoding/binary"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"

	"superflow.local/superflow/internal/brand"
	"superflow.local/superflow/internal/version"
)

const (
	macOSMinimum        = "14.0"
	macOSMinimumVersion = 14 << 16 // Mach-O packs the major, minor and patch versions.
)

func validateMacOSDeployment(file *macho.File) error {
	var minimum uint32
	for _, load := range file.Loads {
		raw := load.Raw()
		switch file.ByteOrder.Uint32(raw[:4]) {
		case 0x32: // LC_BUILD_VERSION
			if len(raw) >= 24 && file.ByteOrder.Uint32(raw[8:12]) == 1 {
				minimum = file.ByteOrder.Uint32(raw[12:16])
			}
		case 0x24: // LC_VERSION_MIN_MACOSX
			if len(raw) >= 16 {
				minimum = file.ByteOrder.Uint32(raw[8:12])
			}
		}
	}
	if minimum == 0 {
		return fmt.Errorf("无法确认 Mach-O 文件的最低 macOS 版本")
	}
	if minimum > macOSMinimumVersion {
		return fmt.Errorf("最低 macOS 版本为 %d.%d.%d，安装包要求支持 macOS %s",
			minimum>>16, minimum>>8&255, minimum&255, macOSMinimum)
	}
	return nil
}

func bundleMac(executable, opusLibrary, opusLicense string) (string, error) {
	return bundleMacAt("dist", executable, opusLibrary, opusLicense)
}
func bundleMacAt(root, executable, opusLibrary, opusLicense string, notices ...[]byte) (string, error) {
	file, err := macho.Open(executable)
	if err != nil {
		return "", err
	}
	deploymentErr := validateMacOSDeployment(file)
	_ = file.Close()
	if deploymentErr != nil {
		return "", fmt.Errorf("SuperFlow: %w", deploymentErr)
	}
	bundle := filepath.Join(root, "SuperFlow.app")
	contents := filepath.Join(bundle, "Contents")
	macos := filepath.Join(contents, "MacOS")
	resources := filepath.Join(contents, "Resources")
	for _, dir := range []string{macos, resources} {
		if err := os.MkdirAll(dir, 0755); err != nil {
			return "", err
		}
	}
	if err := copyFile(executable, filepath.Join(macos, "SuperFlow"), 0755); err != nil {
		return "", err
	}
	icon, err := brand.PNG(1024)
	if err != nil {
		return "", err
	}
	icns := make([]byte, 16)
	copy(icns, "icns")
	binary.BigEndian.PutUint32(icns[4:8], uint32(16+len(icon)))
	copy(icns[8:12], "ic10")
	binary.BigEndian.PutUint32(icns[12:16], uint32(8+len(icon)))
	icns = append(icns, icon...)
	if err = os.WriteFile(filepath.Join(resources, "SuperFlow.icns"), icns, 0644); err != nil {
		return "", err
	}
	if err = os.WriteFile(filepath.Join(resources, "SuperFlow.png"), icon, 0644); err != nil {
		return "", err
	}
	if len(notices) > 0 {
		if err = os.WriteFile(filepath.Join(resources, "THIRD_PARTY_NOTICES.txt"), notices[0], 0644); err != nil {
			return "", err
		}
	}
	localized := filepath.Join(resources, "zh-Hans.lproj")
	if err = os.MkdirAll(localized, 0755); err != nil {
		return "", err
	}
	const permissionsZH = `"NSLocalNetworkUsageDescription" = "SuperFlow 与已配对的局域网设备共享屏幕、声音、键鼠与剪贴板。";
"NSMicrophoneUsageDescription" = "SuperFlow 仅在开启麦克风共享后采集声音，并发送给选定的设备。";
`
	if err = os.WriteFile(filepath.Join(localized, "InfoPlist.strings"), []byte(permissionsZH), 0644); err != nil {
		return "", err
	}
	plist := fmt.Sprintf(`<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>app.superflow.desktop</string>
<key>CFBundleDevelopmentRegion</key><string>en</string>
<key>CFBundleName</key><string>SuperFlow</string>
<key>CFBundleDisplayName</key><string>SuperFlow</string>
<key>CFBundleExecutable</key><string>SuperFlow</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>%s</string>
<key>CFBundleVersion</key><string>%d</string>
<key>CFBundleIconFile</key><string>SuperFlow</string>
<key>LSMinimumSystemVersion</key><string>%s</string>
<key>LSUIElement</key><true/>
<key>NSHighResolutionCapable</key><true/>
<key>NSLocalNetworkUsageDescription</key><string>SuperFlow shares screen content, audio, input, and clipboard text with paired devices on your local network.</string>
<key>NSMicrophoneUsageDescription</key><string>SuperFlow captures your microphone when you enable microphone sharing and sends the audio to the selected device.</string>
</dict></plist>
`, version.Number, version.Build, macOSMinimum)
	if err = os.WriteFile(filepath.Join(contents, "Info.plist"), []byte(plist), 0644); err != nil {
		return "", err
	}
	if opusLibrary != "" {
		if opusLicense == "" {
			return "", fmt.Errorf("包含 Opus 时请同时提供 --opus-license")
		}
		dir := filepath.Join(contents, "Frameworks")
		if err = os.MkdirAll(dir, 0755); err != nil {
			return "", err
		}
		if err = copyFile(opusLibrary, filepath.Join(dir, "libopus.0.dylib"), 0755); err != nil {
			return "", err
		}
		if err = copyFile(opusLicense, filepath.Join(resources, "Opus-LICENSE.txt"), 0644); err != nil {
			return "", err
		}
	}
	cmd := exec.Command("codesign", "--force", "--deep", "--sign", "-", bundle)
	cmd.Stdout = os.Stdout
	cmd.Stderr = os.Stderr
	if err = cmd.Run(); err != nil {
		return "", err
	}
	return bundle, nil
}
func copyFile(source, destination string, mode os.FileMode) error {
	b, err := os.ReadFile(source)
	if err != nil {
		return err
	}
	return os.WriteFile(destination, b, mode)
}
