// Copyright 2026 TIER IV, inc.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Time synchronization domains of the description and the peripherals outside them.

use awsd_base::{pyfmt, Value};
use indexmap::{IndexMap, IndexSet};

use super::base::{EeResult, Node, LOGGER};
use super::pyops::{get, get_or, list_repr, seq_or_empty, sorted, sorted_set};
use super::resolve::{Peripheral, Resolver, TimeSyncDomain, TimeSyncMember};

impl Resolver<'_> {
    /// Domains with the connection path from the grandmaster to each member.
    pub(crate) fn time_sync(&self) -> EeResult<Vec<TimeSyncDomain>> {
        let domains = self.named(&self.architecture.time_sync, "time sync domain", "the architecture")?;
        let mut member_of: IndexMap<Node, &Value> = IndexMap::new();
        let mut records = Vec::with_capacity(domains.len());
        for (name, domain) in &domains {
            let place = format!("time sync domain '{}'", name.py_str());
            let grandmaster_text = self.require(domain, "grandmaster", &place)?;
            let grandmaster = self.node(
                grandmaster_text,
                &format!("grandmaster of {place}"),
                &Value::Null,
                false,
            )?;
            let mut members = Vec::new();
            for text in seq_or_empty(get(domain, "members"))?.iter() {
                let node = self.node(text, &format!("member of {place}"), &Value::Null, false)?;
                if node == grandmaster {
                    return Err(self.fail(format!("{place} lists its grandmaster '{}' as a member", text.py_str())));
                }
                if let Some(other) = member_of.get(&node) {
                    return Err(self.fail(format!(
                        "interface '{}' is a member of time sync domains '{}' and '{}'",
                        text.py_str(),
                        other.py_str(),
                        name.py_str()
                    )));
                }
                member_of.insert(node.clone(), name);
                let mut path = None;
                if self.wired() {
                    let found = self.path(std::slice::from_ref(&grandmaster), |reached| *reached == node, false);
                    let Some(found) = found else {
                        return Err(self.fail(format!(
                            "{place}: no connection path joins grandmaster '{}' to '{}'",
                            grandmaster_text.py_str(),
                            text.py_str()
                        )));
                    };
                    path = Some(found.ids);
                }
                members.push(TimeSyncMember { node, path });
            }
            let source = get(domain, "source");
            if !source.is_null() && domain.get("reference").is_some() {
                return Err(self.fail(format!("{place} has a source domain and takes no reference")));
            }
            records.push(TimeSyncDomain {
                name: name.clone(),
                description: get_or(domain, "description", ""),
                profile: get(domain, "profile").clone(),
                reference: get(domain, "reference").clone(),
                source: source.clone(),
                grandmaster,
                members,
            });
        }
        for record in &records {
            let declared = record.source.is_str() && domains.contains_key(&record.source);
            if !record.source.is_null() && !declared {
                return Err(self.fail(format!(
                    "time sync domain '{}' has undeclared source domain '{}' {}",
                    record.name.py_str(),
                    record.source.py_str(),
                    list_repr(&sorted(domains.keys().cloned().collect())?)
                )));
            }
        }
        for record in &records {
            if record.source.is_null() {
                continue;
            }
            let device = &record.grandmaster.0;
            let is_member = member_of
                .iter()
                .any(|(node, domain)| node.0 == *device && **domain == record.source);
            if !is_member {
                return Err(self.fail(format!(
                    "time sync domain '{}' takes its time from '{}', of which device '{}' has no member interface",
                    record.name.py_str(),
                    record.source.py_str(),
                    device.py_str()
                )));
            }
            let mut chain = vec![record.name.clone()];
            let mut source = record.source.clone();
            while !source.is_null() {
                if chain.contains(&source) {
                    return Err(self.fail(format!(
                        "time sync domains {} take their time from each other",
                        list_repr(&chain)
                    )));
                }
                // Every source is a declared domain by now.
                let next = domains
                    .get(&source)
                    .map_or(Value::Null, |domain| get(domain, "source").clone());
                chain.push(source);
                source = next;
            }
        }
        Ok(records)
    }

    /// Warns of a peripheral whose device is synchronized while the device of a gateway node's compute unit has
    /// no interface on that time base.
    ///
    /// Domains linked by their source share one time base.
    pub(crate) fn warn_time_sync(&self, peripherals: &[Peripheral], domains: &[TimeSyncDomain]) -> EeResult<()> {
        let source_of: IndexMap<&Value, &Value> = domains.iter().map(|domain| (&domain.name, &domain.source)).collect();
        let mut base: IndexMap<&Value, &Value> = IndexMap::new();
        for name in source_of.keys() {
            let mut root = *name;
            // A chain of sources ends: time_sync lets none of them close.
            for _ in 0..=source_of.len() {
                match source_of.get(root) {
                    Some(source) if !source.is_null() && source_of.contains_key(*source) => root = *source,
                    _ => break,
                }
            }
            base.insert(*name, root);
        }
        // The time bases of each interface: sets in Python, sorted where they are read.
        let mut bases_of: IndexMap<&Node, IndexSet<&Value>> = IndexMap::new();
        for domain in domains {
            let ends = std::iter::once(&domain.grandmaster).chain(domain.members.iter().map(|member| &member.node));
            for end in ends {
                if let Some(root) = base.get(&domain.name) {
                    bases_of.entry(end).or_default().insert(*root);
                }
            }
        }
        for peripheral in peripherals {
            let device = &peripheral.device;
            let bases_on = |device: &Value| -> IndexSet<&Value> {
                let on_device = bases_of.iter().filter(|(node, _)| node.0 == *device);
                on_device.flat_map(|(_, found)| found.iter().copied()).collect()
            };
            let synchronized = bases_on(device);
            if synchronized.is_empty() {
                continue;
            }
            let host_devices: IndexSet<&Value> = peripheral.hosts.iter().map(|host| &host.device).collect();
            for host_device in host_devices {
                if bases_on(host_device).iter().any(|found| synchronized.contains(found)) {
                    continue;
                }
                let mut units: Vec<&String> = peripheral
                    .hosts
                    .iter()
                    .filter(|host| host.device == *host_device)
                    .map(|host| &host.compute_unit)
                    .collect();
                units.sort();
                units.dedup();
                LOGGER.warning(format!(
                    "E/E architecture '{}': peripheral '{}' is synchronized by {}, which device '{}' of its compute \
                     unit(s) {} is not{}",
                    self.architecture.name,
                    peripheral.name.py_str(),
                    list_repr(&sorted_set(synchronized.iter().map(|base| (*base).clone()))?),
                    host_device.py_str(),
                    pyfmt::str_list_repr(&units),
                    self.source
                ));
            }
        }
        Ok(())
    }
}
