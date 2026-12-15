//! `ProjectModel::validate` (docs/pint/05, "Validation").

use super::{ImagePin, ProjectModel};
use buildsys::manifest::{resolved_image_layout, validate_image_features};
use snafu::{Snafu, ensure};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum ValidationError {
    #[snafu(display("the project must declare at least one `[vendor.<name>]`"))]
    NoVendors,

    #[snafu(display(
        "{what} references unknown vendor `{vendor}`; add a `[vendor.{vendor}]` table"
    ))]
    UnknownVendor { what: String, vendor: String },

    #[snafu(display(
        "vendor `{sdk_vendor}` collides with the SDK vendor address of `{kit_vendor}` \
         (`//vendor/{kit_vendor}-sdk`); rename one of them"
    ))]
    VendorNameCollision {
        sdk_vendor: String,
        kit_vendor: String,
    },

    #[snafu(display("package `{package}` depends on unknown package `{depend}`"))]
    UnknownDependency { package: String, depend: String },

    #[snafu(display("kit `{kit}` includes unknown package `{package}`"))]
    UnknownKitPackage { kit: String, package: String },

    #[snafu(display("variant `{variant}` includes unknown local package `{package}`"))]
    UnknownVariantPackage { variant: String, package: String },

    #[snafu(display("{what} depends on unknown local kit `{kit}`"))]
    UnknownKit { what: String, kit: String },

    #[snafu(display("kit `{kit}` is declared both locally and as an external kit"))]
    KitDeclaredTwice { kit: String },

    #[snafu(display("external kit `{vendor}/{name}` is declared more than once"))]
    DuplicateExternalKit { vendor: String, name: String },

    #[snafu(display("{what} dependency cycle: {}", cycle.join(" -> ")))]
    DependencyCycle { what: String, cycle: Vec<String> },

    #[snafu(display("variant `{variant}` has an invalid name: {source}"))]
    VariantName {
        variant: String,
        source: bottlerocket_variant::error::Error,
    },

    #[snafu(display("variant `{variant}`: {source}"))]
    ImageFeatures {
        variant: String,
        source: Box<buildsys::manifest::Error>,
    },

    #[snafu(display("variant `{variant}` embeds guest image `{guest}`: {reason}"))]
    GuestImage {
        variant: String,
        guest: String,
        reason: String,
    },

    #[snafu(display("{target}: must set exactly one of `digest` or `local-path`"))]
    PinSource { target: String },

    #[snafu(display("{target}: local-path {} does not exist", path.display()))]
    PinPathMissing {
        target: String,
        path: std::path::PathBuf,
    },

    #[snafu(display(
        "kit-override references kit `{vendor}/{name}`, which Twoliter.toml does not declare"
    ))]
    PinUnknownKit { vendor: String, name: String },

    #[snafu(display("sdk-override targets `{got}` but the project SDK is `{want}`"))]
    PinSdkMismatch { got: String, want: String },

    #[snafu(display("{addr} is not in {lock}; run `pint update` to resolve it"))]
    Unlocked { addr: String, lock: String },

    #[snafu(display(
        "{lock} resolved {addr} from {uri}, but it is now pulled from `{registry}/{repo}`; run \
         `pint update` to resolve it there"
    ))]
    LockedRegistry {
        addr: String,
        lock: String,
        uri: String,
        registry: String,
        repo: String,
    },
}

/// What `validate` checks beyond the model's internal consistency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidateOptions {
    /// Require every unpinned external image to be in the lock. `pint update` turns this off.
    pub require_lock: bool,
}

impl Default for ValidateOptions {
    fn default() -> Self {
        Self { require_lock: true }
    }
}

/// Fails with the first cycle found in `graph`, by depth-first search.
fn check_acyclic(
    what: &str,
    graph: &BTreeMap<&str, &BTreeSet<String>>,
) -> Result<(), ValidationError> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        Visiting,
        Done,
    }
    fn visit<'a>(
        what: &str,
        graph: &BTreeMap<&'a str, &'a BTreeSet<String>>,
        name: &'a str,
        marks: &mut BTreeMap<&'a str, Mark>,
        stack: &mut Vec<&'a str>,
    ) -> Result<(), ValidationError> {
        match marks.get(name) {
            Some(Mark::Done) => return Ok(()),
            Some(Mark::Visiting) => {
                let start = stack.iter().position(|n| *n == name).unwrap_or(0);
                let mut cycle: Vec<String> = stack[start..].iter().map(|n| n.to_string()).collect();
                cycle.push(name.to_string());
                return DependencyCycleSnafu { what, cycle }.fail();
            }
            None => {}
        }
        marks.insert(name, Mark::Visiting);
        stack.push(name);
        if let Some(&edges) = graph.get(name) {
            for next in edges {
                visit(what, graph, next, marks, stack)?;
            }
        }
        stack.pop();
        marks.insert(name, Mark::Done);
        Ok(())
    }

    let mut marks = BTreeMap::new();
    for name in graph.keys() {
        visit(what, graph, name, &mut marks, &mut Vec::new())?;
    }
    Ok(())
}

fn check_pin(model: &ProjectModel, pin: &ImagePin, target: String) -> Result<(), ValidationError> {
    ensure!(
        pin.digest.is_some() != pin.local_path.is_some(),
        PinSourceSnafu { target }
    );
    if let Some(local) = &pin.local_path {
        let path = model.path(local);
        ensure!(path.exists(), PinPathMissingSnafu { target, path });
    }
    Ok(())
}

/// Whether `uri` (`<registry>/<name>:<tag>` or `@<digest>`) names image `name` in `registry`.
fn in_registry(uri: &str, registry: &str, name: &str) -> bool {
    let base = registry
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/');
    uri.strip_prefix(base)
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(|rest| rest.split([':', '@']).next())
        .is_some_and(|repo| repo == name)
}

impl ProjectModel {
    /// Checks that every reference resolves, the package graph is acyclic, each variant's image
    /// features are compatible, and, when required, that external images are locked.
    pub fn validate(&self, options: ValidateOptions) -> Result<(), ValidationError> {
        self.validate_vendors()?;
        self.validate_references()?;
        self.validate_acyclic()?;
        self.validate_variants()?;
        self.validate_overrides()?;
        if options.require_lock {
            self.validate_lock()?;
        }
        Ok(())
    }

    fn validate_vendors(&self) -> Result<(), ValidationError> {
        ensure!(!self.vendors.is_empty(), NoVendorsSnafu);
        for name in self.vendors.keys() {
            if let Some(stripped) = name.strip_suffix("-sdk") {
                ensure!(
                    !self.vendors.contains_key(stripped),
                    VendorNameCollisionSnafu {
                        sdk_vendor: name,
                        kit_vendor: stripped,
                    }
                );
            }
        }
        let known = |vendor: &str, what: String| {
            ensure!(
                self.vendors.contains_key(vendor),
                UnknownVendorSnafu { what, vendor }
            );
            Ok(())
        };
        known(&self.sdk.vendor, format!("sdk `{}`", self.sdk.name))?;
        for kit in &self.external_kits {
            known(&kit.vendor, format!("kit `{}`", kit.name))?;
        }
        for kit in self.kits.values() {
            known(&kit.vendor, format!("local kit `{}`", kit.name))?;
        }
        for vendor in self.overrides.vendor.keys() {
            known(vendor, "override".to_string())?;
        }
        Ok(())
    }

    fn validate_references(&self) -> Result<(), ValidationError> {
        let kits_exist = |what: String, kits: &BTreeSet<String>| {
            for kit in kits {
                ensure!(
                    self.kits.contains_key(kit),
                    UnknownKitSnafu {
                        what: what.clone(),
                        kit,
                    }
                );
            }
            Ok(())
        };
        for pkg in self.packages.values() {
            kits_exist(format!("package `{}`", pkg.name), &pkg.kits)?;
            for depend in &pkg.depends {
                ensure!(
                    self.packages.contains_key(depend),
                    UnknownDependencySnafu {
                        package: &pkg.name,
                        depend,
                    }
                );
            }
        }
        let mut external = BTreeSet::new();
        for kit in &self.external_kits {
            ensure!(
                external.insert((&kit.vendor, &kit.name)),
                DuplicateExternalKitSnafu {
                    vendor: &kit.vendor,
                    name: &kit.name,
                }
            );
        }
        for kit in self.kits.values() {
            kits_exist(format!("kit `{}`", kit.name), &kit.kits)?;
            ensure!(
                self.external_kit(&kit.vendor, &kit.name).is_none(),
                KitDeclaredTwiceSnafu { kit: &kit.name }
            );
            for package in &kit.packages {
                ensure!(
                    self.packages.contains_key(package),
                    UnknownKitPackageSnafu {
                        kit: &kit.name,
                        package,
                    }
                );
            }
        }
        for variant in self.variants.values() {
            for package in &variant.local_packages {
                ensure!(
                    self.packages.contains_key(package),
                    UnknownVariantPackageSnafu {
                        variant: &variant.name,
                        package,
                    }
                );
            }
            kits_exist(format!("variant `{}`", variant.name), &variant.kits)?;
        }
        Ok(())
    }

    fn validate_acyclic(&self) -> Result<(), ValidationError> {
        let packages = self
            .packages
            .iter()
            .map(|(name, pkg)| (name.as_str(), &pkg.depends))
            .collect();
        check_acyclic("package", &packages)?;
        let kits = self
            .kits
            .iter()
            .map(|(name, kit)| (name.as_str(), &kit.kits))
            .collect();
        check_acyclic("kit", &kits)?;
        // Lowering adds edges between the two graphs: a package build requires its kits, and a
        // kit build requires its packages. Nodes are `package:<p>` and `kit:<k>`.
        let mut combined: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (name, pkg) in &self.packages {
            let edges = pkg
                .depends
                .iter()
                .map(|d| format!("package:{d}"))
                .chain(pkg.kits.iter().map(|k| format!("kit:{k}")))
                .collect();
            combined.insert(format!("package:{name}"), edges);
        }
        for (name, kit) in &self.kits {
            let edges = kit
                .packages
                .iter()
                .map(|p| format!("package:{p}"))
                .chain(kit.kits.iter().map(|k| format!("kit:{k}")))
                .collect();
            combined.insert(format!("kit:{name}"), edges);
        }
        let graph = combined.iter().map(|(k, v)| (k.as_str(), v)).collect();
        check_acyclic("package and kit", &graph)
    }

    fn validate_variants(&self) -> Result<(), ValidationError> {
        for variant in self.variants.values() {
            bottlerocket_variant::Variant::new(&variant.name)
                .and_then(|v| v.with_overrides(&variant.attribute_overrides()))
                .map_err(|source| ValidationError::VariantName {
                    variant: variant.name.clone(),
                    source,
                })?;
            let manifest = &variant.manifest;
            let features = manifest.resolved_image_features();
            let format = manifest.image_format.as_ref();
            let layout = resolved_image_layout(&manifest.image_layout, &features, format);
            validate_image_features(&features, &layout, format).map_err(|source| {
                ValidationError::ImageFeatures {
                    variant: variant.name.clone(),
                    source: Box::new(source),
                }
            })?;
            self.validate_guest_images(variant)?;
        }
        let guests: BTreeMap<String, BTreeSet<String>> = self
            .variants
            .iter()
            .map(|(name, v)| (name.clone(), v.guest_names()))
            .collect();
        let graph = guests.iter().map(|(k, v)| (k.as_str(), v)).collect();
        check_acyclic("guest image", &graph)
    }

    /// The checks buildsys makes of `guest-images`, with a project variant in place of a direct
    /// build dependency.
    fn validate_guest_images(&self, variant: &super::Variant) -> Result<(), ValidationError> {
        let Some(guests) = &variant.manifest.guest_images else {
            return Ok(());
        };
        let fail = |guest: &str, reason: &str| {
            GuestImageSnafu {
                variant: &variant.name,
                guest,
                reason,
            }
            .fail()
        };
        if !guests.is_empty()
            && variant.manifest.image_format == Some(buildsys::manifest::ImageFormat::Eif)
        {
            let first = guests.keys().next().map(String::as_str).unwrap_or_default();
            return fail(first, "an EIF variant cannot embed guest images");
        }
        for (guest, path) in guests {
            if guest == &variant.name {
                return fail(guest, "a variant cannot embed itself");
            }
            if guest.is_empty() || guest.contains([':', '\n']) {
                return fail(
                    guest,
                    "the name may not be empty or contain `:` or a newline",
                );
            }
            if !self.variants.contains_key(guest) {
                return fail(guest, "the project has no variant of that name");
            }
            let text = path.to_string_lossy();
            if !path.is_absolute()
                || text.contains([':', '\n'])
                || path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
            {
                return fail(
                    guest,
                    "the install path must be absolute, without `..`, `:`, or newlines",
                );
            }
        }
        Ok(())
    }

    fn validate_overrides(&self) -> Result<(), ValidationError> {
        for pin in &self.overrides.kit_override {
            check_pin(
                self,
                pin,
                format!("kit-override `{}/{}`", pin.vendor, pin.name),
            )?;
            ensure!(
                self.external_kit(&pin.vendor, &pin.name).is_some(),
                PinUnknownKitSnafu {
                    vendor: &pin.vendor,
                    name: &pin.name,
                }
            );
        }
        if let Some(pin) = &self.overrides.sdk_override {
            check_pin(self, pin, format!("sdk-override `{}`", pin.name))?;
            ensure!(
                pin.name == self.sdk.name && pin.vendor == self.sdk.vendor,
                PinSdkMismatchSnafu {
                    got: format!("{}/{}", pin.vendor, pin.name),
                    want: format!("{}/{}", self.sdk.vendor, self.sdk.name),
                }
            );
        }
        Ok(())
    }

    /// Each unpinned image must be locked, from its effective registry and repository: the lock is
    /// reused as long as the requirements match, so a registry override would otherwise be
    /// ignored.
    fn validate_lock(&self) -> Result<(), ValidationError> {
        let check = |addr: String, image: &super::ImageRef| {
            let locked = self.lock.as_ref().and_then(|lock| lock.images.get(&addr));
            let lock = self.lock_file();
            let Some(locked) = locked else {
                return UnlockedSnafu { addr, lock }.fail();
            };
            let (registry, repo) = self
                .image_location(&image.vendor, &image.name)
                .unwrap_or_default();
            ensure!(
                in_registry(&locked.uri, registry, repo),
                LockedRegistrySnafu {
                    addr,
                    lock,
                    uri: &locked.uri,
                    registry,
                    repo,
                }
            );
            Ok(())
        };
        if self.overrides.sdk_override.is_none() {
            check(crate::lower::sdk_addr(self), &self.sdk)?;
        }
        for kit in &self.external_kits {
            if self.overrides.kit(&kit.vendor, &kit.name).is_none() {
                check(crate::lower::kit_addr(&kit.vendor, &kit.name), kit)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod test {
    use super::*;
    use crate::model::*;
    use std::path::PathBuf;

    /// A minimal valid model: one vendor, the SDK locked, one package.
    pub(crate) fn model() -> ProjectModel {
        let sdk = ImageRef {
            name: "bottlerocket-sdk".into(),
            vendor: "bottlerocket".into(),
            version: "=0.83.0".parse().unwrap(),
        };
        ProjectModel {
            root: PathBuf::from("/project"),
            origin: Origin::V3,
            release_version: "1.0.0".into(),
            project_vendor: "bottlerocket".into(),
            sdk,
            vendors: BTreeMap::from([(
                "bottlerocket".into(),
                Vendor {
                    registry: "public.ecr.aws/bottlerocket".into(),
                },
            )]),
            external_kits: Vec::new(),
            packages: BTreeMap::from([("a".to_string(), package("a", &[]))]),
            kits: BTreeMap::new(),
            variants: BTreeMap::new(),
            lock: Some(Lock {
                digest: "0".into(),
                images: BTreeMap::from([(
                    "//bottlerocket-sdk".into(),
                    LockedImage {
                        kind: "image".into(),
                        uri: "public.ecr.aws/bottlerocket/bottlerocket-sdk:v0.83.0".into(),
                        digest: "sha256:00".into(),
                    },
                )]),
            }),
            overrides: Overrides::default(),
            storage: StorageConfig::default(),
            layout: Layout::default(),
        }
    }

    pub(crate) fn package(name: &str, depends: &[&str]) -> Package {
        Package {
            name: name.into(),
            rpm_name: name.into(),
            dir: PathBuf::from("packages").join(name),
            spec: format!("{name}.spec").into(),
            depends: depends.iter().map(|d| d.to_string()).collect(),
            kits: BTreeSet::new(),
            external_files: Vec::new(),
            source_groups: Vec::new(),
            variant_sensitive: None,
            package_features: Vec::new(),
            module_signing: false,
            releases_url: None,
            inputs: InputSet::default(),
        }
    }

    fn variant(name: &str, manifest: &str) -> Variant {
        Variant {
            name: name.into(),
            dir: PathBuf::from("variants").join(name),
            manifest: toml::from_str(manifest).unwrap(),
            local_packages: BTreeSet::new(),
            kits: BTreeSet::new(),
        }
    }

    fn err(model: &ProjectModel) -> String {
        model
            .validate(ValidateOptions::default())
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn valid_model_passes() {
        model().validate(ValidateOptions::default()).unwrap();
    }

    #[test]
    fn rejects_unknown_dependency() {
        let mut m = model();
        m.packages.insert("b".into(), package("b", &["ghost"]));
        assert!(err(&m).contains("unknown package `ghost`"));
    }

    #[test]
    fn rejects_cycles() {
        let mut m = model();
        m.packages.insert("a".into(), package("a", &["b"]));
        m.packages.insert("b".into(), package("b", &["c"]));
        m.packages.insert("c".into(), package("c", &["a"]));
        assert_eq!(err(&m), "package dependency cycle: a -> b -> c -> a");

        let mut m = model();
        for (name, deps) in [("k1", "k2"), ("k2", "k1")] {
            m.kits.insert(
                name.into(),
                Kit {
                    name: name.into(),
                    vendor: "bottlerocket".into(),
                    dir: format!("kits/{name}").into(),
                    packages: BTreeSet::new(),
                    kits: BTreeSet::from([deps.to_string()]),
                },
            );
        }
        assert_eq!(err(&m), "kit dependency cycle: k1 -> k2 -> k1");
    }

    #[test]
    fn checks_guest_images() {
        let guest = |name: &str, guests: &str, format: &str| {
            variant(name, &format!("{format}\n[guest-images]\n{guests}"))
        };
        let with = |variants: Vec<Variant>| {
            let mut m = model();
            for v in variants {
                m.variants.insert(v.name.clone(), v);
            }
            m
        };
        let ok = with(vec![
            guest("aws-dev", "metal-dev = \"/usr/share/guests/metal\"", ""),
            variant("metal-dev", ""),
        ]);
        ok.validate(ValidateOptions::default()).unwrap();

        let msg = err(&with(vec![guest("aws-dev", "ghost-dev = \"/g\"", "")]));
        assert!(msg.contains("no variant of that name"), "{msg}");
        let msg = err(&with(vec![guest("aws-dev", "aws-dev = \"/g\"", "")]));
        assert!(msg.contains("cannot embed itself"), "{msg}");
        let msg = err(&with(vec![
            guest("aws-dev", "metal-dev = \"guests\"", ""),
            variant("metal-dev", ""),
        ]));
        assert!(msg.contains("must be absolute"), "{msg}");
        let msg = err(&with(vec![
            guest("aws-dev", "metal-dev = \"/g\"", "image-format = \"eif\""),
            variant("metal-dev", ""),
        ]));
        assert!(msg.contains("EIF variant"), "{msg}");
        let msg = err(&with(vec![
            guest("aws-dev", "metal-dev = \"/g\"", ""),
            guest("metal-dev", "aws-dev = \"/g\"", ""),
        ]));
        assert_eq!(
            msg,
            "guest image dependency cycle: aws-dev -> metal-dev -> aws-dev"
        );
    }

    #[test]
    fn rejects_unknown_vendor() {
        let mut m = model();
        m.external_kits.push(ImageRef {
            name: "core-kit".into(),
            vendor: "ghost".into(),
            version: "=1.0.0".parse().unwrap(),
        });
        assert!(err(&m).contains("unknown vendor `ghost`"));
    }

    #[test]
    fn rejects_sdk_vendor_collision() {
        let mut m = model();
        m.vendors.insert(
            "bottlerocket-sdk".into(),
            Vendor {
                registry: "x".into(),
            },
        );
        assert!(err(&m).contains("collides"));
    }

    #[test]
    fn rejects_unknown_kit_and_variant_packages() {
        let mut m = model();
        m.kits.insert(
            "k".into(),
            Kit {
                name: "k".into(),
                vendor: "bottlerocket".into(),
                dir: "kits/k".into(),
                packages: BTreeSet::from(["ghost".to_string()]),
                kits: BTreeSet::new(),
            },
        );
        assert!(err(&m).contains("kit `k` includes unknown package `ghost`"));

        let mut m = model();
        let mut v = variant("aws-dev", "");
        v.local_packages.insert("ghost".into());
        m.variants.insert(v.name.clone(), v);
        assert!(err(&m).contains("unknown local package `ghost`"));

        let mut m = model();
        let mut v = variant("aws-dev", "");
        v.kits.insert("ghost-kit".into());
        m.variants.insert(v.name.clone(), v);
        assert!(err(&m).contains("variant `aws-dev` depends on unknown local kit `ghost-kit`"));

        let mut m = model();
        m.packages
            .get_mut("a")
            .unwrap()
            .kits
            .insert("ghost-kit".into());
        assert!(err(&m).contains("package `a` depends on unknown local kit"));
    }

    #[test]
    fn rejects_incompatible_image_features() {
        let mut m = model();
        let v = variant(
            "aws-dev",
            "image-features = { standalone-image = true, uefi-secure-boot = true }",
        );
        m.variants.insert(v.name.clone(), v);
        let msg = err(&m);
        assert!(msg.contains("uefi-secure-boot"), "{msg}");
    }

    #[test]
    fn rejects_bad_variant_name() {
        let mut m = model();
        let v = variant("aws", "");
        m.variants.insert(v.name.clone(), v);
        assert!(err(&m).contains("invalid name"));
    }

    #[test]
    fn lock_check_is_skipped_for_update() {
        let mut m = model();
        m.external_kits.push(ImageRef {
            name: "core-kit".into(),
            vendor: "bottlerocket".into(),
            version: "=1.0.0".parse().unwrap(),
        });
        assert!(err(&m).contains("//kits/bottlerocket/core-kit is not in edo.lock.json"));
        m.validate(ValidateOptions {
            require_lock: false,
        })
        .unwrap();

        // A pinned kit needs no lock entry.
        m.overrides.kit_override.push(ImagePin {
            name: "core-kit".into(),
            vendor: "bottlerocket".into(),
            version: "1.0.0".parse().unwrap(),
            digest: Some("sha256:00".into()),
            local_path: None,
        });
        m.validate(ValidateOptions::default()).unwrap();
    }

    #[test]
    fn rejects_duplicate_external_kits() {
        let mut m = model();
        m.lock = None;
        for version in ["=1.0.0", "=2.0.0"] {
            m.external_kits.push(ImageRef {
                name: "core-kit".into(),
                vendor: "bottlerocket".into(),
                version: version.parse().unwrap(),
            });
        }
        let msg = m
            .validate(ValidateOptions {
                require_lock: false,
            })
            .unwrap_err()
            .to_string();
        assert_eq!(
            msg,
            "external kit `bottlerocket/core-kit` is declared more than once"
        );
    }

    #[test]
    fn rejects_package_and_kit_cycles() {
        let mut m = model();
        m.packages.get_mut("a").unwrap().kits.insert("k".into());
        m.kits.insert(
            "k".into(),
            Kit {
                name: "k".into(),
                vendor: "bottlerocket".into(),
                dir: "kits/k".into(),
                packages: BTreeSet::from(["a".to_string()]),
                kits: BTreeSet::new(),
            },
        );
        assert_eq!(
            err(&m),
            "package and kit dependency cycle: kit:k -> package:a -> kit:k"
        );
    }

    #[test]
    fn rejects_locks_from_another_registry() {
        let mut m = model();
        m.overrides.vendor.insert(
            "bottlerocket".into(),
            Vendor {
                registry: "example.com/mirror".into(),
            },
        );
        let msg = err(&m);
        assert!(
            msg.contains(
                "now pulled from `example.com/mirror/bottlerocket-sdk`; run `pint update`"
            ),
            "{msg}"
        );
        // A per-image redirect moves the expected repository too.
        m.overrides.vendor.clear();
        m.overrides.image.insert(
            "bottlerocket".into(),
            BTreeMap::from([(
                "bottlerocket-sdk".to_string(),
                ImageOverride {
                    registry: None,
                    name: Some("sdk-mirror".into()),
                },
            )]),
        );
        let msg = err(&m);
        assert!(
            msg.contains("public.ecr.aws/bottlerocket/sdk-mirror`"),
            "{msg}"
        );
        m.origin = Origin::Legacy { schema_version: 2 };
        assert!(err(&m).starts_with("Twoliter.lock resolved"), "{}", err(&m));
        assert!(in_registry(
            "public.ecr.aws/bottlerocket/bottlerocket-sdk:v0.83.0",
            "https://public.ecr.aws/bottlerocket/",
            "bottlerocket-sdk"
        ));
        assert!(!in_registry(
            "public.ecr.aws/bottlerocket/other/bottlerocket-sdk:v0.83.0",
            "public.ecr.aws/bottlerocket",
            "bottlerocket-sdk"
        ));
    }

    #[test]
    fn rejects_missing_pin_paths() {
        let mut m = model();
        let dir = tempfile::tempdir().unwrap();
        m.root = dir.path().to_path_buf();
        let mut pin = ImagePin {
            name: "bottlerocket-sdk".into(),
            vendor: "bottlerocket".into(),
            version: "0.83.0".parse().unwrap(),
            digest: None,
            local_path: Some("sdk.tar".into()),
        };
        m.overrides.sdk_override = Some(pin.clone());
        assert!(err(&m).contains("sdk.tar does not exist"));
        std::fs::write(dir.path().join("sdk.tar"), "").unwrap();
        pin.local_path = Some(dir.path().join("sdk.tar"));
        m.overrides.sdk_override = Some(pin);
        m.validate(ValidateOptions::default()).unwrap();
    }

    #[test]
    fn rejects_bad_pins() {
        let mut m = model();
        m.overrides.sdk_override = Some(ImagePin {
            name: "other-sdk".into(),
            vendor: "bottlerocket".into(),
            version: "1.0.0".parse().unwrap(),
            digest: Some("sha256:00".into()),
            local_path: None,
        });
        assert!(err(&m).contains("project SDK is `bottlerocket/bottlerocket-sdk`"));

        let mut m = model();
        m.overrides.kit_override.push(ImagePin {
            name: "ghost".into(),
            vendor: "bottlerocket".into(),
            version: "1.0.0".parse().unwrap(),
            digest: None,
            local_path: None,
        });
        assert!(err(&m).contains("exactly one of"));
    }
}
