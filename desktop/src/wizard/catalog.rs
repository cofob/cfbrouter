use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Default, Deserialize)]
pub(crate) struct Catalog {
    pub(super) engines: Vec<Engine>,
}

#[derive(Deserialize)]
pub(super) struct Engine {
    pub provider: String,
    pub base_url: String,
    pub status: String,
    pub models: Vec<Model>,
}

impl Engine {
    pub(super) fn name(&self) -> &str {
        match self.provider.as_str() {
            "ollama" => "Ollama",
            "lm_studio" => "LM Studio",
            _ => &self.provider,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Model {
    #[serde(rename = "model")]
    pub name: String,
    pub operation: String,
    #[serde(skip)]
    pub selected: bool,
    #[serde(skip)]
    pub cpu_only: bool,
}

impl Catalog {
    pub(super) fn refresh(&mut self, mut next: Self) {
        for engine in &mut next.engines {
            let Some(old) = self
                .engines
                .iter()
                .find(|old| old.provider == engine.provider && old.base_url == engine.base_url)
            else {
                continue;
            };
            for model in &mut engine.models {
                if let Some(previous) = old
                    .models
                    .iter()
                    .find(|old| old.name == model.name && old.selected)
                {
                    model.selected = true;
                    model.cpu_only = previous.cpu_only;
                    model.operation.clone_from(&previous.operation);
                }
            }
        }
        *self = next;
    }

    pub(super) fn profiles(&self, mut existing: Vec<Value>) -> Vec<Value> {
        let start = existing.len();
        for mut profile in self.selected() {
            if existing.iter().any(|other| {
                ["provider", "base_url", "model", "operation"]
                    .iter()
                    .all(|key| other[key] == profile[key])
            }) {
                continue;
            }
            let mut index = existing.len() + 1;
            while existing
                .iter()
                .any(|other| other["id"] == format!("local-{index}"))
            {
                index += 1;
            }
            profile["id"] = format!("local-{index}").into();
            existing.push(profile);
        }
        existing.split_off(start)
    }

    pub(super) fn selected(&self) -> impl Iterator<Item = Value> + '_ {
        self.engines.iter().flat_map(|engine| {
            engine
                .models
                .iter()
                .filter(|model| model.selected)
                .map(move |model| {
                    json!({
                        "provider": engine.provider,
                        "model": model.name,
                        "operation": model.operation,
                        "streaming": model.operation == "chat.completions",
                        "resource_group": "gpu-0",
                        "requires_gpu": !model.cpu_only,
                        "base_url": engine.base_url,
                    })
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn catalog() -> Catalog {
        serde_json::from_value(
            json!({"engines":[{"provider":"ollama","base_url":"http://127.0.0.1:11434",
            "status":"online","models":[{"model":"chat:7b","operation":"chat.completions"},
            {"model":"embed","operation":"embeddings"}]}]}),
        )
        .unwrap()
    }

    #[test]
    fn importing_twice_preserves_existing_profiles_and_avoids_id_collisions() {
        let mut list = catalog();
        list.engines[0].models[0].selected = true;
        let old = list.profiles(vec![json!({"id":"local-2"})]);
        assert_eq!(old[0]["id"], "local-3");
        assert_eq!(old[0]["streaming"], true);
        assert_eq!(list.profiles(old.clone()), Vec::<Value>::new());
        list.engines[0].models[1].selected = true;
        let new = list.profiles(old);
        assert_eq!(new.len(), 1);
        assert_eq!(new[0]["model"], "embed");
    }

    #[test]
    fn only_explicit_choices_survive_a_rescan() {
        let mut list = catalog();
        assert_eq!(list.selected().count(), 0);
        list.engines[0].models[1].selected = true;
        list.engines[0].models[1].cpu_only = true;
        let mut next = catalog();
        next.engines[0].models.reverse();
        list.refresh(next);
        let picked = list.selected().collect::<Vec<_>>();
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0]["model"], "embed");
        assert_eq!(picked[0]["streaming"], false);
        assert_eq!(picked[0]["requires_gpu"], false);
        list.refresh(Catalog::default());
        assert_eq!(list.selected().count(), 0);
    }
}
