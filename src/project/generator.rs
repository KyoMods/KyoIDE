use std::path::{Component, Path, PathBuf};

use crate::config::models::ProjectConfig;
use crate::config::store::ConfigStore;
use crate::error::{KyoError, KyoResult};
use crate::types::{BuildProfile, HostPath, ProjectKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectTemplate {
    XtoolSwiftUI,
    XtoolUiKit,
    TheosTweak,
    AnathemaXcode,
    BazelIos,
}

impl ProjectTemplate {
    pub const ALL: [ProjectTemplate; 5] = [
        Self::XtoolSwiftUI,
        Self::XtoolUiKit,
        Self::TheosTweak,
        Self::AnathemaXcode,
        Self::BazelIos,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::XtoolSwiftUI => "SwiftUI app",
            Self::XtoolUiKit => "UIKit app",
            Self::TheosTweak => "Theos tweak",
            Self::AnathemaXcode => "Xcode project",
            Self::BazelIos => "Bazel app",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::XtoolSwiftUI => "SwiftPM target built with xtool",
            Self::XtoolUiKit => "Programmatic UIKit built with xtool",
            Self::TheosTweak => "Logos .x hook tweak (.deb or .dylib)",
            Self::AnathemaXcode => "xcodebuild inside headless Anathema VM",
            Self::BazelIos => "MODULE.bazel with rules_apple",
        }
    }

    pub fn monogram(self) -> &'static str {
        match self {
            Self::XtoolSwiftUI => "Sw",
            Self::XtoolUiKit => "UK",
            Self::TheosTweak => "Th",
            Self::AnathemaXcode => "Xc",
            Self::BazelIos => "Bz",
        }
    }

    pub fn profile(self) -> BuildProfile {
        match self {
            Self::XtoolSwiftUI | Self::XtoolUiKit => BuildProfile::Xtool,
            Self::TheosTweak => BuildProfile::Theos,
            Self::AnathemaXcode => BuildProfile::AnathemaVm,
            Self::BazelIos => BuildProfile::Bazel,
        }
    }

    pub fn kind(self) -> ProjectKind {
        match self {
            Self::XtoolSwiftUI | Self::XtoolUiKit => ProjectKind::Xtool,
            Self::TheosTweak => ProjectKind::Theos,
            Self::AnathemaXcode => ProjectKind::Xcode,
            Self::BazelIos => ProjectKind::Bazel,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TheosSchemeOption {
    Rootless,
    Rootful,
    SideloadDylib,
}

impl TheosSchemeOption {
    pub const ALL: [Self; 3] = [Self::Rootless, Self::Rootful, Self::SideloadDylib];

    pub fn label(self) -> &'static str {
        match self {
            Self::Rootless => "Rootless",
            Self::Rootful => "Rootful",
            Self::SideloadDylib => "Sideload .dylib",
        }
    }
}

#[derive(Debug, Clone)]
pub struct NewProjectSpec {
    pub template: ProjectTemplate,
    pub name: String,
    pub parent_dir: HostPath,
    pub org_id: String,
    pub min_ios: String,
    pub theos_scheme: TheosSchemeOption,
    pub tweak_target_bundle: String,
    pub use_cocoapods: bool,
    pub bazel_bzlmod: bool,
}

impl NewProjectSpec {
    pub fn sanitized_name(&self) -> String {
        self.name
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect()
    }

    pub fn swift_module_name(&self) -> String {
        let base = self.sanitized_name().replace('-', "_");
        if base.is_empty() {
            "MyApp".to_owned()
        } else if base.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            format!("App{base}")
        } else {
            base
        }
    }

    pub fn computed_bundle_id(&self) -> String {
        let org = self.org_id.trim().trim_end_matches('.');
        let suffix = self.sanitized_name();
        let org = if org.is_empty() { "com.example" } else { org };
        if self.template == ProjectTemplate::TheosTweak {
            format!("{org}.{}", suffix.to_lowercase())
        } else {
            format!("{org}.{suffix}")
        }
    }

    pub fn target_dir(&self) -> HostPath {
        self.parent_dir.join(self.name.trim())
    }

    pub fn validate(&self) -> Result<(), String> {
        let trimmed = self.name.trim();
        if trimmed.is_empty() {
            return Err("Project name cannot be empty.".to_owned());
        }
        if trimmed.len() > 64 {
            return Err("Project name is too long (max 64 characters).".to_owned());
        }
        if !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err("Use only ASCII letters, digits, '-' or '_'.".to_owned());
        }
        if self.parent_dir.as_path().as_os_str().is_empty() {
            return Err("Choose a destination directory.".to_owned());
        }
        let target = self.target_dir();
        if detect_project_kind(self.parent_dir.as_path()) != ProjectKind::Unknown {
            return Err(
                "Selected folder already contains a project — use Open instead of New Project."
                    .to_owned(),
            );
        }
        if target.as_path().exists()
            && let Ok(mut rd) = std::fs::read_dir(target.as_path())
            && rd.next().is_some()
        {
            return Err("Destination folder already exists and is not empty.".to_owned());
        }
        let org = self.org_id.trim();
        if org.is_empty()
            || !org
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
        {
            return Err("Organization ID must be a valid reverse-DNS identifier.".to_owned());
        }
        Ok(())
    }
}

pub fn default_projects_dir() -> HostPath {
    directories::UserDirs::new()
        .map(|u| u.home_dir().join("Projects"))
        .unwrap_or_else(|| PathBuf::from("."))
        .into()
}

/// Detects the project kind from marker files at `root`.
pub fn detect_project_kind(root: &Path) -> ProjectKind {
    if root.join("xtool.yml").exists() {
        ProjectKind::Xtool
    } else if root.join("Makefile").exists() && root.join("control").exists() {
        ProjectKind::Theos
    } else if root.join("MODULE.bazel").exists() || root.join("WORKSPACE").exists() {
        ProjectKind::Bazel
    } else if root.join("project.yml").exists()
        || std::fs::read_dir(root)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                let name = e.file_name();
                let s = name.to_string_lossy();
                s.ends_with(".xcodeproj") || s.ends_with(".xcworkspace")
            })
    {
        ProjectKind::Xcode
    } else {
        ProjectKind::Unknown
    }
}

pub fn project_monogram(kind: ProjectKind) -> &'static str {
    match kind {
        ProjectKind::Xtool => "Sw",
        ProjectKind::Theos => "Th",
        ProjectKind::Xcode => "Xc",
        ProjectKind::Bazel => "Bz",
        ProjectKind::Unknown => "iO",
    }
}

pub fn project_profile(kind: ProjectKind) -> BuildProfile {
    match kind {
        ProjectKind::Xtool => BuildProfile::Xtool,
        ProjectKind::Theos => BuildProfile::Theos,
        ProjectKind::Xcode => BuildProfile::AnathemaVm,
        ProjectKind::Bazel => BuildProfile::Bazel,
        ProjectKind::Unknown => BuildProfile::Xtool,
    }
}

/// Generates a new project tree safely on disk and persists `.kyoide/project.toml`.
pub async fn create_project(spec: NewProjectSpec) -> KyoResult<HostPath> {
    if let Err(msg) = spec.validate() {
        return Err(KyoError::Config {
            code: "PROJ_INVALID",
            message: msg,
        });
    }

    let name = spec.name.trim();
    if Path::new(name)
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(KyoError::UnsafePath {
            code: "PROJ_PATH_TRAVERSAL",
            path: name.to_owned(),
        });
    }

    let root = spec.target_dir();
    let files = render_template_files(&spec);

    for (rel_path, content) in files {
        let full = root.join(&rel_path);
        if let Some(parent) = full.as_path().parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(full.as_path(), content).await?;
    }

    let proj_cfg = ProjectConfig {
        active_profile: spec.template.profile(),
        bundle_id_override: Some(spec.computed_bundle_id()),
        display_name_override: Some(name.to_owned()),
        ..ProjectConfig::default()
    };
    let store = ConfigStore::from_dir(root.clone());
    store.save_project(&root, &proj_cfg)?;

    Ok(root)
}

fn render_template_files(spec: &NewProjectSpec) -> Vec<(String, String)> {
    let module = spec.swift_module_name();
    let bundle_id = spec.computed_bundle_id();
    let min_ios = spec.min_ios.trim();
    let gitignore = ".build/\n.theos/\nxtool/\n*.ipa\n*.deb\n*.dylib\n.DS_Store\n.kyoide/\n".to_owned();

    match spec.template {
        ProjectTemplate::XtoolSwiftUI => vec![
            (
                "xtool.yml".to_owned(),
                format!("version: 1\nbundleID: {bundle_id}\n"),
            ),
            (
                "Package.swift".to_owned(),
                format!(
                    "// swift-tools-version: 6.0\nimport PackageDescription\n\nlet package = Package(\n    name: \"{module}\",\n    platforms: [\n        .iOS(.v{})\n    ],\n    products: [\n        .library(\n            name: \"{module}\",\n            targets: [\"{module}\"]\n        )\n    ],\n    targets: [\n        .target(\n            name: \"{module}\"\n        )\n    ]\n)\n",
                    min_ios.split('.').next().unwrap_or("17")
                ),
            ),
            (
                format!("Sources/{module}/{module}App.swift"),
                format!(
                    "import SwiftUI\n\n@main\nstruct {module}App: App {{\n    var body: some Scene {{\n        WindowGroup {{\n            ContentView()\n        }}\n    }}\n}}\n"
                ),
            ),
            (
                format!("Sources/{module}/ContentView.swift"),
                format!(
                    "import SwiftUI\n\nstruct ContentView: View {{\n    var body: some View {{\n        VStack(spacing: 12) {{\n            Image(systemName: \"hammer.fill\")\n                .font(.system(size: 36))\n                .foregroundStyle(.indigo)\n            Text(\"{module}\")\n                .font(.title2.weight(.semibold))\n            Text(\"Built with KyoIDE + xtool\")\n                .font(.subheadline)\n                .foregroundStyle(.secondary)\n        }}\n        .padding()\n    }}\n}}\n"
                ),
            ),
            (".gitignore".to_owned(), gitignore),
        ],
        ProjectTemplate::XtoolUiKit => vec![
            (
                "xtool.yml".to_owned(),
                format!("version: 1\nbundleID: {bundle_id}\n"),
            ),
            (
                "Package.swift".to_owned(),
                format!(
                    "// swift-tools-version: 6.0\nimport PackageDescription\n\nlet package = Package(\n    name: \"{module}\",\n    platforms: [\n        .iOS(.v{})\n    ],\n    products: [\n        .library(name: \"{module}\", targets: [\"{module}\"])\n    ],\n    targets: [\n        .target(name: \"{module}\")\n    ]\n)\n",
                    min_ios.split('.').next().unwrap_or("17")
                ),
            ),
            (
                format!("Sources/{module}/AppDelegate.swift"),
                format!(
                    "import UIKit\n\n@main\nfinal class AppDelegate: UIResponder, UIApplicationDelegate {{\n    var window: UIWindow?\n\n    func application(\n        _ application: UIApplication,\n        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?\n    ) -> Bool {{\n        let window = UIWindow(frame: UIScreen.main.bounds)\n        window.rootViewController = ViewController()\n        window.makeKeyAndVisible()\n        self.window = window\n        return true\n    }}\n}}\n"
                ),
            ),
            (
                format!("Sources/{module}/ViewController.swift"),
                format!(
                    "import UIKit\n\nfinal class ViewController: UIViewController {{\n    override func viewDidLoad() {{\n        super.viewDidLoad()\n        view.backgroundColor = .systemBackground\n        let label = UILabel()\n        label.text = \"{module} — UIKit\"\n        label.font = .systemFont(ofSize: 20, weight: .semibold)\n        label.translatesAutoresizingMaskIntoConstraints = false\n        view.addSubview(label)\n        NSLayoutConstraint.activate([\n            label.centerXAnchor.constraint(equalTo: view.centerXAnchor),\n            label.centerYAnchor.constraint(equalTo: view.centerYAnchor),\n        ])\n    }}\n}}\n"
                ),
            ),
            (".gitignore".to_owned(), gitignore),
        ],
        ProjectTemplate::TheosTweak => {
            let scheme_line = match spec.theos_scheme {
                TheosSchemeOption::Rootless => "THEOS_PACKAGE_SCHEME = rootless\n",
                TheosSchemeOption::Rootful => "",
                TheosSchemeOption::SideloadDylib => "# Sideload mode: KyoIDE injects the built .dylib via zsign -l\n",
            };
            let target_bundle = if spec.tweak_target_bundle.trim().is_empty() {
                "com.apple.springboard"
            } else {
                spec.tweak_target_bundle.trim()
            };
            vec![
                (
                    "Makefile".to_owned(),
                    format!(
                        "TARGET := iphone:clang:latest:{min_ios}\n{scheme_line}INSTALL_TARGET_PROCESSES = SpringBoard\n\ninclude $(THEOS)/makefiles/common.mk\n\nTWEAK_NAME = {module}\n\n{module}_FILES = Tweak.x\n{module}_CFLAGS = -fobjc-arc\n\ninclude $(THEOS_MAKE_PATH)/tweak.mk\n"
                    ),
                ),
                (
                    "control".to_owned(),
                    format!(
                        "Package: {bundle_id}\nName: {module}\nVersion: 0.1.0\nArchitecture: iphoneos-arm64\nDescription: iOS tweak created with KyoIDE\nMaintainer: Developer\nAuthor: Developer\nSection: Tweaks\nDepends: mobilesubstrate (>= 0.9.5000)\n"
                    ),
                ),
                (
                    format!("{module}.plist"),
                    format!(
                        "{{ Filter = {{ Bundles = ( \"{target_bundle}\" ); }}; }}\n"
                    ),
                ),
                (
                    "Tweak.x".to_owned(),
                    format!(
                        "#import <UIKit/UIKit.h>\n\n%hook SpringBoard\n\n- (void)applicationDidFinishLaunching:(id)application {{\n    %orig;\n    NSLog(@\"[{module}] Loaded via KyoIDE + Theos\");\n}}\n\n%end\n\n%ctor {{\n    @autoreleasepool {{\n        %init;\n    }}\n}}\n"
                    ),
                ),
                (".gitignore".to_owned(), gitignore),
            ]
        }
        ProjectTemplate::AnathemaXcode => {
            let mut files = vec![
                (
                    "project.yml".to_owned(),
                    format!(
                        "name: {module}\noptions:\n  bundleIdPrefix: {}\ntargets:\n  {module}:\n    type: application\n    platform: iOS\n    deploymentTarget: \"{min_ios}\"\n    sources: [Sources]\n    settings:\n      PRODUCT_BUNDLE_IDENTIFIER: {bundle_id}\n      INFOPLIST_FILE: Info.plist\n",
                        spec.org_id.trim()
                    ),
                ),
                (
                    "Info.plist".to_owned(),
                    format!(
                        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n    <key>CFBundleIdentifier</key>\n    <string>{bundle_id}</string>\n    <key>CFBundleName</key>\n    <string>{module}</string>\n    <key>CFBundleShortVersionString</key>\n    <string>1.0</string>\n    <key>CFBundleVersion</key>\n    <string>1</string>\n</dict>\n</plist>\n"
                    ),
                ),
                (
                    "Sources/App.swift".to_owned(),
                    format!(
                        "import SwiftUI\n\n@main\nstruct {module}App: App {{\n    var body: some Scene {{\n        WindowGroup {{\n            ContentView()\n        }}\n    }}\n}}\n"
                    ),
                ),
                (
                    "Sources/ContentView.swift".to_owned(),
                    format!(
                        "import SwiftUI\n\nstruct ContentView: View {{\n    var body: some View {{\n        Text(\"{module} (Anathema VM)\")\n            .padding()\n    }}\n}}\n"
                    ),
                ),
                (".gitignore".to_owned(), gitignore),
            ];
            if spec.use_cocoapods {
                files.push((
                    "Podfile".to_owned(),
                    format!(
                        "platform :ios, '{min_ios}'\nuse_frameworks!\n\ntarget '{module}' do\n  # Add CocoaPods dependencies here\nend\n"
                    ),
                ));
            }
            files
        }
        ProjectTemplate::BazelIos => {
            let root_file = if spec.bazel_bzlmod {
                (
                    "MODULE.bazel".to_owned(),
                    format!(
                        "module(name = \"{}\", version = \"0.1.0\")\n\nbazel_dep(name = \"rules_apple\", version = \"3.16.0\")\nbazel_dep(name = \"rules_swift\", version = \"2.3.0\")\n",
                        module.to_lowercase()
                    ),
                )
            } else {
                (
                    "WORKSPACE".to_owned(),
                    format!("# Legacy Bazel workspace for {module}\n"),
                )
            };
            vec![
                root_file,
                (
                    "BUILD.bazel".to_owned(),
                    format!(
                        "load(\"@rules_apple//apple:ios.bzl\", \"ios_application\")\nload(\"@rules_swift//swift:swift.bzl\", \"swift_library\")\n\nswift_library(\n    name = \"{module}Lib\",\n    srcs = glob([\"Sources/**/*.swift\"]),\n)\n\nios_application(\n    name = \"{module}\",\n    bundle_id = \"{bundle_id}\",\n    families = [\"iphone\"],\n    infoplists = [\"Info.plist\"],\n    minimum_os_version = \"{min_ios}\",\n    deps = [\":{module}Lib\"],\n)\n"
                    ),
                ),
                (
                    "Info.plist".to_owned(),
                    format!(
                        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n    <key>CFBundleIdentifier</key>\n    <string>{bundle_id}</string>\n    <key>CFBundleName</key>\n    <string>{module}</string>\n</dict>\n</plist>\n"
                    ),
                ),
                (
                    "Sources/App.swift".to_owned(),
                    format!(
                        "import SwiftUI\n\n@main\nstruct {module}App: App {{\n    var body: some Scene {{\n        WindowGroup {{\n            ContentView()\n        }}\n    }}\n}}\n"
                    ),
                ),
                (
                    "Sources/ContentView.swift".to_owned(),
                    format!(
                        "import SwiftUI\n\nstruct ContentView: View {{\n    var body: some View {{\n        Text(\"{module} (Bazel)\")\n            .padding()\n    }}\n}}\n"
                    ),
                ),
                (".gitignore".to_owned(), gitignore),
            ]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_names_and_computes_bundle_ids() {
        let dir = tempfile::tempdir().expect("tempdir");
        let spec = NewProjectSpec {
            template: ProjectTemplate::XtoolSwiftUI,
            name: "PulseApp".to_owned(),
            parent_dir: HostPath(dir.path().to_path_buf()),
            org_id: "com.kyo".to_owned(),
            min_ios: "17.0".to_owned(),
            theos_scheme: TheosSchemeOption::Rootless,
            tweak_target_bundle: "com.apple.springboard".to_owned(),
            use_cocoapods: false,
            bazel_bzlmod: true,
        };
        assert!(spec.validate().is_ok());
        assert_eq!(spec.computed_bundle_id(), "com.kyo.PulseApp");

        let mut bad = spec.clone();
        bad.name = "../escape".to_owned();
        assert!(bad.validate().is_err());

        // Reject creating a new template project inside an existing project folder.
        let existing_proj = dir.path().join("ExistingBazel");
        std::fs::create_dir_all(&existing_proj).expect("mkdir");
        std::fs::write(existing_proj.join("MODULE.bazel"), "module(name = \"x\")\n").expect("w");
        let mut nested = spec;
        nested.parent_dir = HostPath(existing_proj);
        assert!(nested.validate().is_err());
    }

    #[tokio::test]
    async fn generates_xtool_and_theos_projects_and_detects_kind() {
        let dir = tempfile::tempdir().expect("tempdir");

        let xtool_spec = NewProjectSpec {
            template: ProjectTemplate::XtoolSwiftUI,
            name: "DemoSwift".to_owned(),
            parent_dir: HostPath(dir.path().to_path_buf()),
            org_id: "com.example".to_owned(),
            min_ios: "17.0".to_owned(),
            theos_scheme: TheosSchemeOption::Rootless,
            tweak_target_bundle: "com.apple.springboard".to_owned(),
            use_cocoapods: false,
            bazel_bzlmod: true,
        };
        let xtool_root = create_project(xtool_spec).await.expect("create xtool");
        assert!(xtool_root.join("xtool.yml").as_path().exists());
        assert!(xtool_root.join("Package.swift").as_path().exists());
        assert_eq!(detect_project_kind(xtool_root.as_path()), ProjectKind::Xtool);

        let theos_spec = NewProjectSpec {
            template: ProjectTemplate::TheosTweak,
            name: "DemoTweak".to_owned(),
            parent_dir: HostPath(dir.path().to_path_buf()),
            org_id: "com.example".to_owned(),
            min_ios: "16.0".to_owned(),
            theos_scheme: TheosSchemeOption::Rootless,
            tweak_target_bundle: "com.apple.springboard".to_owned(),
            use_cocoapods: false,
            bazel_bzlmod: true,
        };
        let theos_root = create_project(theos_spec).await.expect("create theos");
        assert!(theos_root.join("Makefile").as_path().exists());
        assert!(theos_root.join("Tweak.x").as_path().exists());
        assert_eq!(detect_project_kind(theos_root.as_path()), ProjectKind::Theos);
    }
}
