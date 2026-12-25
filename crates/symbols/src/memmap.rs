//! ELF memory-map analysis using PT_LOAD (LMA/VMA) segments and DWARF CU attribution.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use gimli::{AttributeValue, UnitOffset};
use object::elf::{PT_LOAD, SHF_ALLOC, SHF_EXECINSTR, SHF_WRITE, SHT_NOBITS};
use object::read::elf::{ElfFile32, ProgramHeader, SectionHeader};
use object::{Endianness, Object, ObjectSection, SectionFlags, SectionKind};
use serde::{Deserialize, Serialize};

use crate::db::SymbolDb;
use crate::index::join_path;
use crate::{Result, SymbolError};

/// Target hardware memory region passed from `targets` (keeps `symbols` decoupled).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryRegionSpec {
    pub name: String,
    pub kind: String,
    pub start: u32,
    pub size: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryRegionUsage {
    pub name: String,
    pub kind: String,
    pub start: u32,
    pub end: u32,
    pub size: u32,
    pub used_bytes: u64,
    pub sections: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryMapSection {
    pub name: String,
    pub address: String,
    pub raw_address: u32,
    pub lma: Option<String>,
    pub raw_lma: Option<u32>,
    pub size: u64,
    pub region: String,
    pub kind: String,
    pub occupies_flash: bool,
    pub occupies_ram: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryMapSymbol {
    pub name: String,
    pub address: String,
    pub raw_address: u32,
    pub size: u32,
    pub kind: String,
    pub region: String,
    pub memory_kind: String,
    pub file: Option<String>,
    pub line: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElfMemoryMap {
    pub flash_bytes: u64,
    pub ram_bytes: u64,
    pub regions: Vec<MemoryRegionUsage>,
    pub sections: Vec<MemoryMapSection>,
    pub symbols: Vec<MemoryMapSymbol>,
}

#[derive(Clone, Copy, Debug)]
struct PtLoad {
    offset: u64,
    vaddr: u64,
    paddr: u64,
    filesz: u64,
}

#[derive(Clone, Debug)]
struct AllocSection {
    name: String,
    vma: u32,
    lma: Option<u32>,
    size: u64,
    is_nobits: bool,
    is_write: bool,
    is_exec: bool,
    is_data_kind: bool,
}

fn find_region_index(
    regions: &[MemoryRegionUsage],
    addr: u32,
    prefer_kind: Option<&str>,
) -> Option<usize> {
    let matches = |r: &MemoryRegionUsage| {
        let start = u64::from(r.start);
        let end = start + u64::from(r.size);
        u64::from(addr) >= start && u64::from(addr) < end
    };
    if let Some(kind) = prefer_kind {
        if let Some(idx) = regions.iter().position(|r| r.kind == kind && matches(r)) {
            return Some(idx);
        }
    }
    regions.iter().position(matches)
}

fn parse_alloc_sections(bytes: &[u8]) -> Result<Vec<AllocSection>> {
    if let Ok(elf) = ElfFile32::<Endianness>::parse(bytes) {
        let endian = elf.endian();
        let loads: Vec<PtLoad> = elf
            .elf_program_headers()
            .iter()
            .filter(|ph| ph.p_type(endian) == PT_LOAD)
            .map(|ph| PtLoad {
                offset: u64::from(ph.p_offset(endian)),
                vaddr: u64::from(ph.p_vaddr(endian)),
                paddr: u64::from(ph.p_paddr(endian)),
                filesz: u64::from(ph.p_filesz(endian)),
            })
            .collect();

        let mut out = Vec::new();
        for section in elf.sections() {
            let hdr = section.elf_section_header();
            let flags = hdr.sh_flags(endian);
            let zero = object::elf::SectionFlags(0);
            if (flags & SHF_ALLOC) == zero {
                continue;
            }
            let size = u64::from(hdr.sh_size(endian));
            if size == 0 {
                continue;
            }
            let sh_type = hdr.sh_type(endian);
            let is_nobits = sh_type == SHT_NOBITS;
            let vma = hdr.sh_addr(endian);
            let offset = u64::from(hdr.sh_offset(endian));
            let lma = if is_nobits {
                None
            } else {
                loads
                    .iter()
                    .find(|ph| {
                        ph.filesz > 0 && offset >= ph.offset && offset < ph.offset + ph.filesz
                    })
                    .or_else(|| {
                        loads.iter().find(|ph| {
                            let v = u64::from(vma);
                            ph.filesz > 0 && v >= ph.vaddr && v < ph.vaddr + ph.filesz
                        })
                    })
                    .and_then(|ph| {
                        let delta = offset.saturating_sub(ph.offset);
                        u32::try_from(ph.paddr.saturating_add(delta)).ok()
                    })
            };
            out.push(AllocSection {
                name: section.name().unwrap_or("<unknown>").to_owned(),
                vma,
                lma,
                size,
                is_nobits,
                is_write: (flags & SHF_WRITE) != zero,
                is_exec: (flags & SHF_EXECINSTR) != zero,
                is_data_kind: section.kind() == SectionKind::Data,
            });
        }
        return Ok(out);
    }

    // Fallback for generic object parsing when ELF32 parser is unavailable.
    let object = object::File::parse(bytes).map_err(|e| SymbolError::Object(e.to_string()))?;
    let mut out = Vec::new();
    for section in object.sections() {
        let size = section.size();
        if size == 0 {
            continue;
        }
        let SectionFlags::Elf { sh_flags, .. } = section.flags() else {
            continue;
        };
        if (sh_flags & object::elf::SHF_ALLOC) == object::elf::SectionFlags(0) {
            continue;
        }
        let is_write = (sh_flags & object::elf::SHF_WRITE) != object::elf::SectionFlags(0);
        let is_exec = (sh_flags & object::elf::SHF_EXECINSTR) != object::elf::SectionFlags(0);
        let is_nobits = matches!(
            section.kind(),
            SectionKind::UninitializedData | SectionKind::Tls
        );
        out.push(AllocSection {
            name: section.name().unwrap_or("<unknown>").to_owned(),
            vma: u32::try_from(section.address()).unwrap_or(0),
            lma: None,
            size,
            is_nobits,
            is_write,
            is_exec,
            is_data_kind: section.kind() == SectionKind::Data,
        });
    }
    Ok(out)
}

fn ensure_other_region(
    regions: &mut Vec<MemoryRegionUsage>,
    name: &str,
    kind: &str,
    addr: u32,
) -> usize {
    if let Some(idx) = regions.iter().position(|r| r.name == name) {
        return idx;
    }
    regions.push(MemoryRegionUsage {
        name: name.to_owned(),
        kind: kind.to_owned(),
        start: addr,
        end: addr,
        size: 0,
        used_bytes: 0,
        sections: Vec::new(),
    });
    regions.len() - 1
}

/// Compute section and region usage from raw ELF bytes and optional hardware regions.
pub fn compute_regions_and_sections(
    bytes: &[u8],
    specs: &[MemoryRegionSpec],
) -> Result<(u64, u64, Vec<MemoryRegionUsage>, Vec<MemoryMapSection>)> {
    let alloc = parse_alloc_sections(bytes)?;
    let has_specs = !specs.is_empty();
    let mut regions: Vec<MemoryRegionUsage> = specs
        .iter()
        .filter(|s| s.kind == "flash" || s.kind == "ram")
        .map(|s| MemoryRegionUsage {
            name: s.name.clone(),
            kind: s.kind.clone(),
            start: s.start,
            end: s.start.saturating_add(s.size),
            size: s.size,
            used_bytes: 0,
            sections: Vec::new(),
        })
        .collect();

    if !has_specs {
        regions.push(MemoryRegionUsage {
            name: "FLASH".to_owned(),
            kind: "flash".to_owned(),
            start: 0,
            end: 0,
            size: 0,
            used_bytes: 0,
            sections: Vec::new(),
        });
        regions.push(MemoryRegionUsage {
            name: "RAM".to_owned(),
            kind: "ram".to_owned(),
            start: 0,
            end: 0,
            size: 0,
            used_bytes: 0,
            sections: Vec::new(),
        });
    }

    let mut flash_bytes = 0u64;
    let mut ram_bytes = 0u64;
    let mut sections = Vec::with_capacity(alloc.len());

    for sec in alloc {
        let mut occupies_flash = false;
        let mut occupies_ram = false;
        let primary_region: String;
        let primary_kind: String;

        if has_specs {
            let prefer_vma = if sec.is_nobits || (sec.is_write && !sec.is_exec) {
                Some("ram")
            } else {
                Some("flash")
            };
            let vma_idx = find_region_index(&regions, sec.vma, prefer_vma).unwrap_or_else(|| {
                let fallback_kind = if sec.is_nobits || (sec.is_write && !sec.is_exec) {
                    "ram"
                } else {
                    "flash"
                };
                let label = if fallback_kind == "ram" {
                    "Other (RAM)"
                } else {
                    "Other (Flash)"
                };
                ensure_other_region(&mut regions, label, fallback_kind, sec.vma)
            });

            let vma_kind = regions[vma_idx].kind.clone();
            primary_region = regions[vma_idx].name.clone();
            primary_kind = vma_kind.clone();
            regions[vma_idx].used_bytes = regions[vma_idx].used_bytes.saturating_add(sec.size);
            if !regions[vma_idx].sections.contains(&sec.name) {
                regions[vma_idx].sections.push(sec.name.clone());
            }
            if vma_kind == "flash" {
                flash_bytes = flash_bytes.saturating_add(sec.size);
                occupies_flash = true;
            } else {
                ram_bytes = ram_bytes.saturating_add(sec.size);
                occupies_ram = true;
            }

            // Initialized RAM/TCM sections whose LMA differs from VMA (e.g. `.data`, `.ramfunc`)
            // also occupy their Flash load image region.
            if let Some(lma) = sec.lma {
                if !sec.is_nobits && lma != sec.vma {
                    let lma_idx =
                        find_region_index(&regions, lma, Some("flash")).unwrap_or_else(|| {
                            ensure_other_region(&mut regions, "Other (Flash)", "flash", lma)
                        });
                    if lma_idx != vma_idx {
                        regions[lma_idx].used_bytes =
                            regions[lma_idx].used_bytes.saturating_add(sec.size);
                        if !regions[lma_idx].sections.contains(&sec.name) {
                            regions[lma_idx].sections.push(sec.name.clone());
                        }
                        if regions[lma_idx].kind == "flash" {
                            flash_bytes = flash_bytes.saturating_add(sec.size);
                            occupies_flash = true;
                        } else {
                            ram_bytes = ram_bytes.saturating_add(sec.size);
                            occupies_ram = true;
                        }
                    }
                }
            }
        } else {
            let is_ram = sec.is_nobits || sec.is_data_kind || (sec.is_write && !sec.is_exec);
            let is_dual = !sec.is_nobits
                && (sec.is_data_kind
                    || sec.lma.is_some_and(|lma| lma != sec.vma)
                    || (sec.is_write && !sec.is_exec));
            if is_dual {
                flash_bytes = flash_bytes.saturating_add(sec.size);
                ram_bytes = ram_bytes.saturating_add(sec.size);
                occupies_flash = true;
                occupies_ram = true;
                regions[0].used_bytes = regions[0].used_bytes.saturating_add(sec.size);
                regions[1].used_bytes = regions[1].used_bytes.saturating_add(sec.size);
                regions[0].sections.push(sec.name.clone());
                regions[1].sections.push(sec.name.clone());
                primary_region = "RAM".to_owned();
                primary_kind = "ram".to_owned();
            } else if is_ram {
                ram_bytes = ram_bytes.saturating_add(sec.size);
                occupies_ram = true;
                regions[1].used_bytes = regions[1].used_bytes.saturating_add(sec.size);
                regions[1].sections.push(sec.name.clone());
                primary_region = "RAM".to_owned();
                primary_kind = "ram".to_owned();
            } else {
                flash_bytes = flash_bytes.saturating_add(sec.size);
                occupies_flash = true;
                regions[0].used_bytes = regions[0].used_bytes.saturating_add(sec.size);
                regions[0].sections.push(sec.name.clone());
                primary_region = "FLASH".to_owned();
                primary_kind = "flash".to_owned();
            }
        }

        sections.push(MemoryMapSection {
            name: sec.name,
            address: format!("{:#010x}", sec.vma),
            raw_address: sec.vma,
            lma: sec.lma.map(|a| format!("{a:#010x}")),
            raw_lma: sec.lma,
            size: sec.size,
            region: primary_region,
            kind: primary_kind,
            occupies_flash,
            occupies_ram,
        });
    }

    Ok((flash_bytes, ram_bytes, regions, sections))
}

struct UnitFileCache {
    primary: Option<String>,
    files: Vec<String>,
}

impl SymbolDb {
    fn unit_file_cache(&self, unit_offset: u32) -> UnitFileCache {
        let Ok(unit) = self.unit(unit_offset) else {
            return UnitFileCache {
                primary: None,
                files: Vec::new(),
            };
        };
        let comp_dir = unit
            .comp_dir
            .map(|d| String::from_utf8_lossy(d.slice()).into_owned());
        let primary = unit.name.map(|n| {
            join_path(
                comp_dir.as_deref(),
                None,
                &String::from_utf8_lossy(n.slice()),
            )
        });
        let mut files = Vec::new();
        if let Some(program) = unit.line_program.as_ref() {
            let header = program.header();
            if header.version() < 5 {
                files.push(String::new());
            }
            for file in header.file_names() {
                if let Ok(name) = self.dwarf.attr_string(&unit, file.path_name()) {
                    let dir = file
                        .directory(header)
                        .and_then(|d| self.dwarf.attr_string(&unit, d).ok())
                        .map(|d| String::from_utf8_lossy(d.slice()).into_owned());
                    files.push(join_path(
                        comp_dir.as_deref(),
                        dir.as_deref(),
                        &String::from_utf8_lossy(name.slice()),
                    ));
                } else {
                    files.push(String::new());
                }
            }
        }
        UnitFileCache { primary, files }
    }

    fn symbol_decl_location(
        &self,
        unit_offset: u32,
        die_offset: u32,
        cache: &mut HashMap<u32, UnitFileCache>,
    ) -> (Option<String>, Option<u32>) {
        let entry_cache = cache
            .entry(unit_offset)
            .or_insert_with(|| self.unit_file_cache(unit_offset));
        let mut decl_file: Option<u64> = None;
        let mut decl_line: Option<u32> = None;
        if let Ok(unit) = self.unit(unit_offset) {
            if let Ok(die) = unit.entry(UnitOffset(die_offset as usize)) {
                if let Some(attr) = die.attr(gimli::DW_AT_decl_file) {
                    decl_file = match attr.value() {
                        AttributeValue::FileIndex(idx) => Some(idx),
                        other => other.udata_value(),
                    };
                }
                if let Some(attr) = die.attr(gimli::DW_AT_decl_line) {
                    decl_line = attr.udata_value().and_then(|v| u32::try_from(v).ok());
                }
            }
        }
        let file = decl_file
            .and_then(|idx| entry_cache.files.get(idx as usize))
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| entry_cache.primary.clone());
        (file, decl_line.filter(|&l| l > 0))
    }

    /// Build a complete ELF memory map with per-region usage (LMA/VMA aware) and
    /// DWARF-attributed symbols for Treemap / Top-N inspection.
    pub fn memory_map(
        &self,
        specs: &[MemoryRegionSpec],
        max_symbols: usize,
    ) -> Result<ElfMemoryMap> {
        let (flash_bytes, ram_bytes, regions, sections) =
            compute_regions_and_sections(&self._map, specs)?;

        let classify_addr = |addr: u32, prefer_kind: &str| -> (String, String) {
            if !specs.is_empty() {
                if let Some(idx) = find_region_index(&regions, addr, Some(prefer_kind)) {
                    return (regions[idx].name.clone(), regions[idx].kind.clone());
                }
            }
            if let Some(sec) = sections.iter().find(|s| {
                u64::from(addr) >= u64::from(s.raw_address)
                    && u64::from(addr) < u64::from(s.raw_address) + s.size
            }) {
                return (sec.region.clone(), sec.kind.clone());
            }
            if prefer_kind == "flash" {
                ("FLASH".to_owned(), "flash".to_owned())
            } else {
                ("RAM".to_owned(), "ram".to_owned())
            }
        };

        let mut unit_cache: HashMap<u32, UnitFileCache> = HashMap::new();
        let mut symbols = Vec::new();
        let mut seen_globals = HashSet::new();

        for g in &self.index.globals {
            if g.size == 0 {
                continue;
            }
            let name = self.index.str(g.name);
            if !seen_globals.insert((name, g.addr)) {
                continue;
            }
            let (region, memory_kind) = classify_addr(g.addr, "ram");
            let (file, line) = self.symbol_decl_location(g.unit, g.die, &mut unit_cache);
            symbols.push(MemoryMapSymbol {
                name: name.to_owned(),
                address: format!("{:#010x}", g.addr),
                raw_address: g.addr,
                size: g.size,
                kind: "object".to_owned(),
                region,
                memory_kind,
                file,
                line,
            });
        }

        let mut func_sizes = vec![0u32; self.index.functions.len()];
        for range in &self.index.ranges {
            if let Some(slot) = func_sizes.get_mut(range.function as usize) {
                *slot = slot.saturating_add(range.high.saturating_sub(range.low));
            }
        }
        let mut seen_funcs = HashSet::new();
        for (f, size) in self.index.functions.iter().zip(func_sizes) {
            if size == 0 {
                continue;
            }
            let name = self.index.str(f.name);
            if !seen_funcs.insert((name, f.low)) {
                continue;
            }
            let (region, memory_kind) = classify_addr(f.low, "flash");
            let (file, line) = self.symbol_decl_location(f.unit, f.die, &mut unit_cache);
            symbols.push(MemoryMapSymbol {
                name: name.to_owned(),
                address: format!("{:#010x}", f.low),
                raw_address: f.low,
                size,
                kind: "func".to_owned(),
                region,
                memory_kind,
                file,
                line,
            });
        }

        symbols.sort_by(|a, b| {
            Reverse(a.size)
                .cmp(&Reverse(b.size))
                .then_with(|| a.name.cmp(&b.name))
        });
        if max_symbols > 0 && symbols.len() > max_symbols {
            symbols.truncate(max_symbols);
        }

        Ok(ElfMemoryMap {
            flash_bytes,
            ram_bytes,
            regions,
            sections,
            symbols,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal valid 32-bit little-endian ARM ELF with PT_LOAD headers
    /// and `.text` (FLASH), `.data` (VMA=DTCM, LMA=FLASH), `.bss` (AXI_SRAM).
    fn build_synthetic_cortex_m_elf() -> Vec<u8> {
        let mut buf = vec![0u8; 0x300];
        // ELF32 header (52 bytes)
        buf[0..4].copy_from_slice(b"\x7fELF");
        buf[4] = 1; // ELFCLASS32
        buf[5] = 1; // ELFDATA2LSB
        buf[6] = 1; // EV_CURRENT
        buf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        buf[18..20].copy_from_slice(&40u16.to_le_bytes()); // EM_ARM
        buf[20..24].copy_from_slice(&1u32.to_le_bytes()); // version
        buf[28..32].copy_from_slice(&52u32.to_le_bytes()); // e_phoff
        buf[32..36].copy_from_slice(&0x200u32.to_le_bytes()); // e_shoff
        buf[40..42].copy_from_slice(&52u16.to_le_bytes()); // e_ehsize
        buf[42..44].copy_from_slice(&32u16.to_le_bytes()); // e_phentsize
        buf[44..46].copy_from_slice(&2u16.to_le_bytes()); // e_phnum
        buf[46..48].copy_from_slice(&40u16.to_le_bytes()); // e_shentsize
        buf[48..50].copy_from_slice(&5u16.to_le_bytes()); // e_shnum
        buf[50..52].copy_from_slice(&4u16.to_le_bytes()); // e_shstrndx

        let write_ph = |buf: &mut [u8],
                        idx: usize,
                        off: u32,
                        vaddr: u32,
                        paddr: u32,
                        filesz: u32,
                        memsz: u32| {
            let base = 52 + idx * 32;
            buf[base..base + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
            buf[base + 4..base + 8].copy_from_slice(&off.to_le_bytes());
            buf[base + 8..base + 12].copy_from_slice(&vaddr.to_le_bytes());
            buf[base + 12..base + 16].copy_from_slice(&paddr.to_le_bytes());
            buf[base + 16..base + 20].copy_from_slice(&filesz.to_le_bytes());
            buf[base + 20..base + 24].copy_from_slice(&memsz.to_le_bytes());
            buf[base + 24..base + 28].copy_from_slice(&7u32.to_le_bytes()); // RWX
            buf[base + 28..base + 32].copy_from_slice(&4u32.to_le_bytes());
        };
        // PH 0: .text at 0x0800_0000 (size 0x40), file offset 0x100
        write_ph(&mut buf, 0, 0x100, 0x0800_0000, 0x0800_0000, 0x40, 0x40);
        // PH 1: .data VMA=0x2000_0000, LMA=0x0800_0040 (size 0x20), file offset 0x140
        write_ph(&mut buf, 1, 0x140, 0x2000_0000, 0x0800_0040, 0x20, 0x20);

        // .shstrtab at 0x180
        let shstr = b"\0.text\0.data\0.bss\0.shstrtab\0";
        buf[0x180..0x180 + shstr.len()].copy_from_slice(shstr);

        let write_sh = |buf: &mut [u8],
                        idx: usize,
                        name: u32,
                        ty: u32,
                        flags: u32,
                        addr: u32,
                        off: u32,
                        size: u32| {
            let base = 0x200 + idx * 40;
            buf[base..base + 4].copy_from_slice(&name.to_le_bytes());
            buf[base + 4..base + 8].copy_from_slice(&ty.to_le_bytes());
            buf[base + 8..base + 12].copy_from_slice(&flags.to_le_bytes());
            buf[base + 12..base + 16].copy_from_slice(&addr.to_le_bytes());
            buf[base + 16..base + 20].copy_from_slice(&off.to_le_bytes());
            buf[base + 20..base + 24].copy_from_slice(&size.to_le_bytes());
        };
        // 0: SHT_NULL
        // 1: .text (PROGBITS=1, ALLOC|EXECINSTR=6)
        write_sh(&mut buf, 1, 1, 1, 0x6, 0x0800_0000, 0x100, 0x40);
        // 2: .data (PROGBITS=1, ALLOC|WRITE=3)
        write_sh(&mut buf, 2, 7, 1, 0x3, 0x2000_0000, 0x140, 0x20);
        // 3: .bss (NOBITS=8, ALLOC|WRITE=3) in AXI_SRAM
        write_sh(&mut buf, 3, 13, 8, 0x3, 0x2400_0000, 0x160, 0x100);
        // 4: .shstrtab (STRTAB=3)
        write_sh(&mut buf, 4, 18, 3, 0x0, 0, 0x180, shstr.len() as u32);
        buf
    }

    #[test]
    fn data_counts_in_both_flash_lma_and_ram_vma() {
        let elf = build_synthetic_cortex_m_elf();
        let specs = vec![
            MemoryRegionSpec {
                name: "FLASH".into(),
                kind: "flash".into(),
                start: 0x0800_0000,
                size: 1024 * 1024,
            },
            MemoryRegionSpec {
                name: "DTCM".into(),
                kind: "ram".into(),
                start: 0x2000_0000,
                size: 128 * 1024,
            },
            MemoryRegionSpec {
                name: "AXI_SRAM".into(),
                kind: "ram".into(),
                start: 0x2400_0000,
                size: 320 * 1024,
            },
        ];

        let (flash, ram, regions, sections) =
            compute_regions_and_sections(&elf, &specs).expect("compute regions");
        assert_eq!(flash, 0x40 + 0x20);
        assert_eq!(ram, 0x20 + 0x100);
        assert_eq!(regions[0].used_bytes, 0x60); // FLASH: .text + .data LMA
        assert_eq!(regions[1].used_bytes, 0x20); // DTCM: .data VMA
        assert_eq!(regions[2].used_bytes, 0x100); // AXI_SRAM: .bss

        let data_sec = sections.iter().find(|s| s.name == ".data").unwrap();
        assert!(data_sec.occupies_flash);
        assert!(data_sec.occupies_ram);
        assert_eq!(data_sec.raw_lma, Some(0x0800_0040));
    }

    #[test]
    fn fallback_without_device_specs_matches_totals() {
        let elf = build_synthetic_cortex_m_elf();
        let (flash, ram, regions, _) =
            compute_regions_and_sections(&elf, &[]).expect("compute fallback");
        assert_eq!(flash, 0x60);
        assert_eq!(ram, 0x120);
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0].used_bytes, 0x60);
        assert_eq!(regions[1].used_bytes, 0x120);
    }

    #[test]
    fn unknown_address_creates_other_bucket_without_dropping_bytes() {
        let elf = build_synthetic_cortex_m_elf();
        let only_flash = vec![MemoryRegionSpec {
            name: "FLASH".into(),
            kind: "flash".into(),
            start: 0x0800_0000,
            size: 1024 * 1024,
        }];
        let (flash, ram, regions, _) =
            compute_regions_and_sections(&elf, &only_flash).expect("compute partial");
        assert_eq!(flash, 0x60);
        assert_eq!(ram, 0x120);
        let other = regions.iter().find(|r| r.name == "Other (RAM)").unwrap();
        assert_eq!(other.used_bytes, 0x120);
    }
}
