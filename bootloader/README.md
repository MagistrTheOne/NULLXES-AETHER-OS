# NULLXES ÆTHER OS — STAGE 02.3

Минимальное EFI-приложение для x86_64. Оно выводит сообщения в текстовую
консоль прошивки, ожидает Enter и возвращает управление вызывающей EFI-среде.

## Ручная сборка в Windows PowerShell 5.1

Требуется Rust stable версии 1.91 или новее, установленный через rustup.
Выполните команды из Windows PowerShell 5.1.

```powershell
Set-Location -LiteralPath 'D:\NULLXES\NULLXES AETHER-OS\bootloader'
rustup target add --toolchain stable x86_64-unknown-uefi
if ($LASTEXITCODE -ne 0) { throw 'Failed to install the UEFI target.' }

cargo +stable build --release --target x86_64-unknown-uefi --target-dir target
if ($LASTEXITCODE -ne 0) { throw 'UEFI build failed.' }

New-Item -ItemType Directory -Path '.\target\esp\EFI\BOOT' -Force | Out-Null
Copy-Item -LiteralPath '.\target\x86_64-unknown-uefi\release\aether-bootloader.efi' -Destination '.\target\esp\EFI\BOOT\BOOTX64.EFI' -Force
```

Каталог `target\esp` представляет корень раздела EFI. На загрузочном
носителе разместите файл по пути `\EFI\BOOT\BOOTX64.EFI` от корня
раздела EFI с файловой системой FAT.

Ожидаемый вывод при ручном запуске в UEFI

```text
NULLXES AETHER BOOTLOADER v0.1.0
UEFI INITIALIZED
BOOT ENVIRONMENT READY
PRESS ENTER TO RETURN TO UEFI
```

Другие клавиши игнорируются. После Enter интерфейс прошивки может
перерисовать экран при возврате.
