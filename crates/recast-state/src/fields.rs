use std::{
    any::{Any, type_name},
    collections::BTreeMap,
    io::Write,
    sync::{Arc, Once},
};

trait Stored: Any + Send + Sync {
    fn copy_value(&self) -> Box<dyn Stored>;
}

impl<T: Clone + Send + Sync + 'static> Stored for T {
    fn copy_value(&self) -> Box<dyn Stored> {
        Box::new(self.clone())
    }
}

struct Value {
    kind: &'static str,
    data: Box<dyn Stored>,
}

impl Clone for Value {
    fn clone(&self) -> Self {
        Self {
            kind: self.kind,
            data: self.data.copy_value(),
        }
    }
}

impl Value {
    fn new<T: Clone + Send + Sync + 'static>(value: T) -> Arc<Self> {
        Arc::new(Self {
            kind: type_name::<T>(),
            data: Box::new(value),
        })
    }

    fn get<T: 'static>(&self) -> Option<&T> {
        (self.data.as_ref() as &dyn Any).downcast_ref()
    }
}

/// The last field that fell back because its type changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reset {
    pub key: String,
    pub previous: &'static str,
    pub current: &'static str,
}

impl Reset {
    // A preview may render thousands of frames, including repeated reads of
    // the same incompatible key. Print one actionable line for the agent.
    fn warn_preview(&self, fallback: &str) {
        static FIRST: Once = Once::new();
        if FIRST.is_completed() || !crate::Session::current().is_preview() {
            return;
        }
        FIRST.call_once(|| {
            let label = |text: &str| text.escape_debug().take(80).collect::<String>();
            let _ = writeln!(
                std::io::stderr().lock(),
                "recast: preview reset field '{}' from {} to {} using {}. To preserve it, call Fields::migrate before reading the new type.",
                label(&self.key), label(self.previous), label(self.current), fallback
            );
        });
    }
}

/// Named, copy-on-write state. Cloning the store shares each value until
/// the first mutable access. Values must have the desired Clone semantics.
/// Cloning an Arc to shared interior mutability will still share that data.
///
/// ```
/// use recast_state::Fields;
/// let mut live=Fields::default();
/// *live.field::<u32>("player.score")=42;
/// let mut trial=live.clone();
/// *trial.field::<u32>("player.score")+=8;
/// assert_eq!(live.get("player.score"),Some(&42_u32));
/// ```
#[derive(Clone, Default)]
pub struct Fields {
    data: BTreeMap<String, Arc<Value>>,
    reset: Option<Reset>,
}

impl Fields {
    /// Read without cloning or creating a value.
    pub fn get<T: 'static>(&self, key: &str) -> Option<&T> {
        self.data.get(key)?.get()
    }

    /// Use the type's default on first access or an incompatible edit.
    pub fn field<T: Default + Clone + Send + Sync + 'static>(&mut self, key: &str) -> &mut T {
        self.resolve(key, T::default, "Default::default()")
    }

    /// Specify the fallback value. Matching existing state always wins.
    pub fn with<T: Clone + Send + Sync + 'static>(
        &mut self,
        key: &str,
        fallback: impl FnOnce() -> T,
    ) -> &mut T {
        self.resolve(key, fallback, "the supplied fallback")
    }

    fn resolve<T: Clone + Send + Sync + 'static>(
        &mut self,
        key: &str,
        fallback: impl FnOnce() -> T,
        description: &str,
    ) -> &mut T {
        if self.get::<T>(key).is_none() {
            let next = Value::new(fallback());
            if let Some(old) = self.data.insert(key.into(), next) {
                let reset = Reset {
                    key: key.into(),
                    previous: old.kind,
                    current: type_name::<T>(),
                };
                reset.warn_preview(description);
                self.reset = Some(reset);
            }
        }
        let value = Arc::make_mut(self.data.get_mut(key).unwrap());
        (value.data.as_mut() as &mut dyn Any)
            .downcast_mut()
            .unwrap()
    }

    /// Convert an existing old value before reading it through the new type.
    /// Safe to call each frame when the old and new types differ.
    pub fn migrate<Old: 'static, New: Clone + Send + Sync + 'static>(
        &mut self,
        key: &str,
        convert: impl FnOnce(&Old) -> New,
    ) -> bool {
        let Some(value) = self.get::<Old>(key) else {
            return false;
        };
        let next = Value::new(convert(value));
        self.data.insert(key.into(), next);
        true
    }

    /// Consume the most recent fallback notice. No reset history is kept.
    pub fn take_reset(&mut self) -> Option<Reset> {
        self.reset.take()
    }

    /// Retire keys that no longer belong to the application.
    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.data.retain(|key, _| keep(key))
    }
}
