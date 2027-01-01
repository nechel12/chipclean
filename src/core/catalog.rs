use egui_phosphor::regular as ph;

use super::model::{CategoryId, CleanupCategory, Group, PathSource, Risk, ScanTarget};

pub fn catalog() -> Vec<CleanupCategory> {
    vec![
        CleanupCategory {
            id: CategoryId::TempUser,
            title: "Временные файлы пользователя",
            summary: "%TEMP% текущего профиля",
            icon: ph::FOLDER_SIMPLE,
            group: Group::System,
            risk: Risk::Safe,
            requires_admin: false,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![ScanTarget::path(PathSource::UserTemp)],
        },
        CleanupCategory {
            id: CategoryId::TempWindows,
            title: "Временная папка Windows",
            summary: "C:\\Windows\\Temp",
            icon: ph::WINDOWS_LOGO,
            group: Group::System,
            risk: Risk::Safe,
            requires_admin: true,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![ScanTarget::path(PathSource::Windows { sub: "Temp" })],
        },
        CleanupCategory {
            id: CategoryId::Thumbnails,
            title: "Кэш эскизов",
            summary: "Миниатюры и значки Проводника",
            icon: ph::IMAGES,
            group: Group::System,
            risk: Risk::Safe,
            requires_admin: false,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![ScanTarget::path(PathSource::Env {
                var: "LOCALAPPDATA",
                sub: r"Microsoft\Windows\Explorer",
            })],
        },
        CleanupCategory {
            id: CategoryId::WerReports,
            title: "Отчёты об ошибках",
            summary: "Windows Error Reporting",
            icon: ph::BUG,
            group: Group::System,
            risk: Risk::Safe,
            requires_admin: true,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![
                ScanTarget::path(PathSource::ProgramData {
                    sub: r"Microsoft\Windows\WER",
                }),
                ScanTarget::path(PathSource::Env {
                    var: "LOCALAPPDATA",
                    sub: r"Microsoft\Windows\WER",
                }),
            ],
        },
        CleanupCategory {
            id: CategoryId::CrashDumps,
            title: "Дампы памяти",
            summary: "Аварийные дампы и мини-дампы",
            icon: ph::FILE_X,
            group: Group::System,
            risk: Risk::Caution,
            requires_admin: true,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![
                ScanTarget::path(PathSource::Env {
                    var: "LOCALAPPDATA",
                    sub: "CrashDumps",
                }),
                ScanTarget::path(PathSource::Windows { sub: "Minidump" }),
            ],
        },
        CleanupCategory {
            id: CategoryId::CbsLogs,
            title: "Логи CBS и DISM",
            summary: "Журналы обслуживания компонентов",
            icon: ph::FILE_TEXT,
            group: Group::System,
            risk: Risk::Safe,
            requires_admin: true,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![
                ScanTarget::path(PathSource::Windows { sub: r"Logs\CBS" }),
                ScanTarget::path(PathSource::Windows { sub: r"Logs\DISM" }),
            ],
        },
        CleanupCategory {
            id: CategoryId::UpdateLogs,
            title: "Журналы обновлений",
            summary: "Windows Update и установщик",
            icon: ph::FILE_DOC,
            group: Group::System,
            risk: Risk::Safe,
            requires_admin: true,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![
                ScanTarget::path(PathSource::Windows {
                    sub: r"Logs\WindowsUpdate",
                }),
                ScanTarget::path(PathSource::Windows {
                    sub: "WindowsUpdate.log",
                }),
            ],
        },
        CleanupCategory {
            id: CategoryId::DeliveryOptimization,
            title: "Кэш доставки обновлений",
            summary: "Delivery Optimization",
            icon: ph::CLOUD_ARROW_DOWN,
            group: Group::System,
            risk: Risk::Safe,
            requires_admin: true,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![ScanTarget::path(PathSource::Windows {
                sub: r"SoftwareDistribution\DeliveryOptimization",
            })],
        },
        CleanupCategory {
            id: CategoryId::UpdateCache,
            title: "Загруженные обновления",
            summary: "Пакеты в SoftwareDistribution",
            icon: ph::ARCHIVE,
            group: Group::System,
            risk: Risk::Advanced,
            requires_admin: true,
            extra_confirmation: false,
            default_enabled: false,
            max_only: true,
            targets: vec![ScanTarget::path(PathSource::Windows {
                sub: r"SoftwareDistribution\Download",
            })],
        },
        CleanupCategory {
            id: CategoryId::WindowsOld,
            title: "Предыдущая версия Windows",
            summary: "Папка Windows.old",
            icon: ph::CLOCK_COUNTER_CLOCKWISE,
            group: Group::System,
            risk: Risk::Advanced,
            requires_admin: true,
            extra_confirmation: false,
            default_enabled: false,
            max_only: true,
            targets: vec![ScanTarget::path(PathSource::SystemDrive {
                sub: "Windows.old",
            })],
        },
        CleanupCategory {
            id: CategoryId::EdgeCache,
            title: "Кэш Microsoft Edge",
            summary: "Профили Edge · Cache, Code Cache, GPU",
            icon: ph::BROWSER,
            group: Group::Browsers,
            risk: Risk::Safe,
            requires_admin: false,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![
                ScanTarget::path(PathSource::Env {
                    var: "LOCALAPPDATA",
                    sub: r"Microsoft\Edge\User Data\*\Cache\Cache_Data",
                }),
                ScanTarget::path(PathSource::Env {
                    var: "LOCALAPPDATA",
                    sub: r"Microsoft\Edge\User Data\*\Code Cache",
                }),
                ScanTarget::path(PathSource::Env {
                    var: "LOCALAPPDATA",
                    sub: r"Microsoft\Edge\User Data\*\GPUCache",
                }),
            ],
        },
        CleanupCategory {
            id: CategoryId::ChromeCache,
            title: "Кэш Google Chrome",
            summary: "Профили Chrome · Cache, Code Cache, GPU",
            icon: ph::BROWSER,
            group: Group::Browsers,
            risk: Risk::Safe,
            requires_admin: false,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![
                ScanTarget::path(PathSource::Env {
                    var: "LOCALAPPDATA",
                    sub: r"Google\Chrome\User Data\*\Cache\Cache_Data",
                }),
                ScanTarget::path(PathSource::Env {
                    var: "LOCALAPPDATA",
                    sub: r"Google\Chrome\User Data\*\Code Cache",
                }),
                ScanTarget::path(PathSource::Env {
                    var: "LOCALAPPDATA",
                    sub: r"Google\Chrome\User Data\*\GPUCache",
                }),
            ],
        },
        CleanupCategory {
            id: CategoryId::FirefoxCache,
            title: "Кэш Mozilla Firefox",
            summary: "Профили Firefox · cache2, shader-cache",
            icon: ph::GLOBE,
            group: Group::Browsers,
            risk: Risk::Safe,
            requires_admin: false,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![
                ScanTarget::path(PathSource::Env {
                    var: "LOCALAPPDATA",
                    sub: r"Mozilla\Firefox\Profiles\*\cache2",
                }),
                ScanTarget::path(PathSource::Env {
                    var: "LOCALAPPDATA",
                    sub: r"Mozilla\Firefox\Profiles\*\startupCache",
                }),
                ScanTarget::path(PathSource::Env {
                    var: "LOCALAPPDATA",
                    sub: r"Mozilla\Firefox\Profiles\*\shader-cache",
                }),
            ],
        },
        CleanupCategory {
            id: CategoryId::NvidiaDx,
            title: "Кэш NVIDIA DirectX",
            summary: "Шейдеры DXCache",
            icon: ph::GRAPHICS_CARD,
            group: Group::Browsers,
            risk: Risk::Safe,
            requires_admin: false,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![ScanTarget::path(PathSource::Env {
                var: "LOCALAPPDATA",
                sub: r"NVIDIA\DXCache",
            })],
        },
        CleanupCategory {
            id: CategoryId::NvidiaGl,
            title: "Кэш NVIDIA OpenGL",
            summary: "Шейдеры GLCache",
            icon: ph::GRAPHICS_CARD,
            group: Group::Browsers,
            risk: Risk::Safe,
            requires_admin: false,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![ScanTarget::path(PathSource::Env {
                var: "LOCALAPPDATA",
                sub: r"NVIDIA\GLCache",
            })],
        },
        CleanupCategory {
            id: CategoryId::DirectXShader,
            title: "Кэш шейдеров DirectX",
            summary: "D3DSCache и DirectX Shader Cache",
            icon: ph::CUBE,
            group: Group::Browsers,
            risk: Risk::Safe,
            requires_admin: false,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![
                ScanTarget::path(PathSource::Env {
                    var: "LOCALAPPDATA",
                    sub: "D3DSCache",
                }),
                ScanTarget::path(PathSource::Env {
                    var: "LOCALAPPDATA",
                    sub: r"Microsoft\DirectX Shader Cache",
                }),
            ],
        },
        CleanupCategory {
            id: CategoryId::Quarantine,
            title: "Карантин ChipClean",
            summary: "Файлы из карантина автозагрузки и следов",
            icon: ph::ARCHIVE_BOX,
            group: Group::Personal,
            risk: Risk::Caution,
            requires_admin: false,
            extra_confirmation: true,
            default_enabled: false,
            max_only: false,
            targets: vec![ScanTarget::ChipCleanQuarantine],
        },
        CleanupCategory {
            id: CategoryId::RecycleBin,
            title: "Корзина",
            summary: "Содержимое корзины всех дисков",
            icon: ph::TRASH_SIMPLE,
            group: Group::Personal,
            risk: Risk::Caution,
            requires_admin: false,
            extra_confirmation: true,
            default_enabled: false,
            max_only: false,
            targets: vec![ScanTarget::RecycleBin],
        },
        CleanupCategory {
            id: CategoryId::Downloads,
            title: "Загрузки",
            summary: "Файлы старше заданного срока",
            icon: ph::DOWNLOAD_SIMPLE,
            group: Group::Personal,
            risk: Risk::Caution,
            requires_admin: false,
            extra_confirmation: true,
            default_enabled: false,
            max_only: false,
            targets: vec![ScanTarget::shallow(PathSource::DownloadFolder)],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_cleanup_does_not_target_offline_application_data() {
        for category in catalog().into_iter().filter(|category| {
            matches!(category.id, CategoryId::EdgeCache | CategoryId::ChromeCache)
        }) {
            for target in category.targets {
                let ScanTarget::Path {
                    source: PathSource::Env { sub, .. },
                    ..
                } = target
                else {
                    panic!("unexpected browser target")
                };
                assert!(!sub.contains("Service Worker"));
                assert!(!sub.contains("CacheStorage"));
            }
        }
    }
}
