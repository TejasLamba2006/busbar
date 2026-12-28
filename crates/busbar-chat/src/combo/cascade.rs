use std::cmp::Ordering;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelPrice {
    pub input_per_million: f64,
    pub output_per_million: f64,
}

pub fn order_models_by_cascade(
    models: &[String],
    prices: &std::collections::HashMap<String, ModelPrice>,
) -> Vec<String> {
    if models.len() <= 1 {
        return models.to_vec();
    }
    let mut output = models.to_vec();
    output.sort_by(|a, b| match (price_for(a, prices), price_for(b, prices)) {
        (Some(a), Some(b)) => (a.input_per_million + a.output_per_million)
            .total_cmp(&(b.input_per_million + b.output_per_million)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    });
    output
}

/// Cascade order using the built-in pricing catalogue (Go `OrderModelsByCascade`).
pub fn order_models_by_catalog(models: &[String]) -> Vec<String> {
    let prices = models
        .iter()
        .filter_map(|entry| {
            let (provider, model) = entry.split_once('/')?;
            let pricing = busbar_policy::pricing::get_pricing_for_model(provider, model)?;
            Some((
                entry.clone(),
                ModelPrice {
                    input_per_million: pricing.input_per_1m,
                    output_per_million: pricing.output_per_1m,
                },
            ))
        })
        .collect();
    order_models_by_cascade(models, &prices)
}

fn price_for<'a>(
    entry: &str,
    prices: &'a std::collections::HashMap<String, ModelPrice>,
) -> Option<&'a ModelPrice> {
    let (provider, model) = entry.split_once('/')?;
    if model.is_empty() {
        return None;
    }
    prices.get(&format!("{provider}/{model}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn cascade_sorts_blended_rates_and_keeps_unknowns_last() {
        let models = ["unknown/new".into(), "low/chat".into(), "high/chat".into()];
        let prices = HashMap::from([
            (
                "low/chat".into(),
                ModelPrice {
                    input_per_million: 0.1,
                    output_per_million: 0.2,
                },
            ),
            (
                "high/chat".into(),
                ModelPrice {
                    input_per_million: 1.0,
                    output_per_million: 2.0,
                },
            ),
        ]);
        assert_eq!(
            order_models_by_cascade(&models, &prices),
            ["low/chat", "high/chat", "unknown/new"]
        );
        assert_eq!(models[0], "unknown/new");
    }
}
