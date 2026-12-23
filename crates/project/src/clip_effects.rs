use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use super::{Deserialize, EffectInstance, Serialize};

/// A clip's effects. Copies share one list until one of them is changed: every undo step keeps a
/// copy of the edited sequence, and its other clips cost no copy of their effects, keyframes,
/// masks and analyses. Reads and changes go through the `Vec` it stands for; asking for a mutable
/// one makes the list the clip's own.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ClipEffects(Arc<Vec<EffectInstance>>);

impl std::fmt::Debug for ClipEffects {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl Deref for ClipEffects {
    type Target = Vec<EffectInstance>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for ClipEffects {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.0)
    }
}

impl From<Vec<EffectInstance>> for ClipEffects {
    fn from(effects: Vec<EffectInstance>) -> Self {
        Self(Arc::new(effects))
    }
}

impl FromIterator<EffectInstance> for ClipEffects {
    fn from_iter<I: IntoIterator<Item = EffectInstance>>(effects: I) -> Self {
        effects.into_iter().collect::<Vec<_>>().into()
    }
}

impl IntoIterator for ClipEffects {
    type Item = EffectInstance;
    type IntoIter = std::vec::IntoIter<EffectInstance>;
    fn into_iter(self) -> Self::IntoIter {
        Arc::unwrap_or_clone(self.0).into_iter()
    }
}

impl<'a> IntoIterator for &'a ClipEffects {
    type Item = &'a EffectInstance;
    type IntoIter = std::slice::Iter<'a, EffectInstance>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a> IntoIterator for &'a mut ClipEffects {
    type Item = &'a mut EffectInstance;
    type IntoIter = std::slice::IterMut<'a, EffectInstance>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}
