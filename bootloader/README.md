# NULLXES ÆTHER OS — STAGE 02.4

Минимальное EFI-приложение для x86_64. Оно выводит сообщения в текстовую
консоль прошивки, выводит сводку карты памяти UEFI и ожидает Enter перед
возвратом в вызывающую EFI-среду.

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

AETHER MEMORY DISCOVERY
MEMORY DESCRIPTORS: <count>
CONVENTIONAL RAM: <whole MiB>
RESERVED REGIONS: <count>
RUNTIME REGIONS: <count>
BOOT SERVICES REGIONS: <count>

MEMORY DISCOVERY COMPLETE
PRESS ENTER TO RETURN TO UEFI
```

Другие клавиши игнорируются. После Enter интерфейс прошивки может
перерисовать экран при возврате.

## Карта памяти и срок её действия

- `MEMORY DESCRIPTORS` — число всех дескрипторов в снимке прошивки.
- `CONVENTIONAL RAM` — сумма байтов в дескрипторах `CONVENTIONAL`.
  В консоли она отображается в целых MiB с округлением вниз.
- `RESERVED REGIONS` — число дескрипторов типа `RESERVED`.
- `RUNTIME REGIONS` — число дескрипторов типа `RUNTIME_SERVICES_CODE`
  или `RUNTIME_SERVICES_DATA`, а также областей с атрибутом `RUNTIME`.
  Атрибут может учитываться одновременно со счётчиком по типу.
- `BOOT SERVICES REGIONS` — число дескрипторов типов
  `BOOT_SERVICES_CODE` и `BOOT_SERVICES_DATA`.

Прошивка управляет памятью, пока действуют Boot Services. Сводка описывает
состояние на момент снимка и сама по себе не даёт права использовать эти
физические страницы. Карта может измениться при выделении или освобождении
памяти, включая освобождение её собственного буфера.

Буфер карты выделяется как `LOADER_DATA`. При выходе из функции обнаружения
деструктор карты вызывает `FreePool`. Ошибка `FreePool` обрабатывается
внутри библиотеки и наружу не возвращается. `BootInfo` хранит только числовую сводку, без ссылок,
дескрипторов и ключа карты. Для будущей передачи управления ядру потребуется
свежая полная карта с ключом непосредственно перед `ExitBootServices`.

Если прошивка возвращает ошибку получения карты, загрузчик выводит EFI-статус
и возвращает его после Enter. Нулевой размер области и арифметическое
переполнение отображаются отдельно и возвращают `COMPROMISED_DATA`.
В `uefi 0.41.0` функция `memory_map` сама вызывает панику, если повторное
чтение после выделения буфера возвращает `BUFFER_TOO_SMALL`.
