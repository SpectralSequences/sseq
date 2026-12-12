use std::sync::Arc;

use algebra::{
    Algebra,
    element::AlgebraBasisElement,
    module::{FreeModule, Module, homomorphism::FreeModuleHomomorphism},
};
use anyhow::{Context, anyhow};
use ext::{
    chain_complex::{AugmentedChainComplex, ChainComplex, FreeChainComplex},
    resolution::Resolution as ResolutionInner,
    resolution_homomorphism::ResolutionHomomorphism as ResolutionHomomorphism_,
};
use fp::{matrix::Matrix, prime::ValidPrime};
use once::OnceBiVec;
use rustc_hash::FxHashSet as HashSet;
use serde::Deserialize;
use serde_json::Value;
use sseq::coordinates::Bidegree;

use crate::actions::{Action, Message};
pub type ResolutionHomomorphism<CC> =
    ResolutionHomomorphism_<ResolutionInner<CC>, ResolutionInner<CC>>;

#[derive(Clone)]
struct Cocycle {
    b: Bidegree,
    class: Vec<u32>,
    name: String,
}

pub struct SelfMap<CC: ChainComplex> {
    pub b: Bidegree,
    pub name: String,
    pub map_data: Matrix,
    pub map: ResolutionHomomorphism<CC>,
}

enum UnitResolution<CC: ChainComplex> {
    None,
    Own,
    Some(Box<Resolution<CC>>),
}

pub struct Resolution<CC: ChainComplex> {
    pub inner: Arc<ResolutionInner<CC>>,
    sender: crate::Sender,
    sseq: crate::actions::SseqChoice,

    /// The set of names of all products and self maps
    product_names: HashSet<String>,

    /// A list of all products
    product_list: Vec<Cocycle>,

    unit_resolution: UnitResolution<CC>,

    /// List of filtration one products
    filtration_one_products: Vec<(String, AlgebraBasisElement)>,

    /// s -> t -> idx -> resolution homomorphism to unit resolution. We don't populate this
    /// until we actually have a unit resolution, of course.
    chain_maps_to_unit_resolution: OnceBiVec<OnceBiVec<Vec<ResolutionHomomorphism<CC>>>>,

    /// A list of all self maps
    self_maps: Vec<SelfMap<CC>>,
}

impl Resolution<ext::CCC> {
    pub fn new_from_json(
        json: Value,
        algebra_name: &str,
        sseq: crate::actions::SseqChoice,
        sender: crate::Sender,
    ) -> anyhow::Result<Self> {
        let inner = Arc::new(
            ext::utils::construct((json.clone(), algebra_name), None)
                .context("Failed to construct resolution from module json")?,
        );
        let algebra = inner.algebra();

        let mut result = Self {
            inner,
            sender,
            sseq,

            product_names: HashSet::default(),
            product_list: Vec::new(),
            unit_resolution: UnitResolution::None,

            filtration_one_products: algebra.default_filtration_one_products(),
            self_maps: Vec::new(),
            chain_maps_to_unit_resolution: OnceBiVec::new(0),
        };

        // Add products
        if !json["products"].is_null() {
            for prod in json["products"]
                .as_array()
                .ok_or_else(|| anyhow!("`products` field is not an array"))?
            {
                let prod_deg = Bidegree::s_t(
                    prod["hom_deg"]
                        .as_i64()
                        .ok_or_else(|| anyhow!("product `hom_deg` is not an integer"))?
                        as i32,
                    prod["int_deg"]
                        .as_i64()
                        .ok_or_else(|| anyhow!("product `int_deg` is not an integer"))?
                        as i32,
                );
                let class: Vec<u32> = Vec::<u32>::deserialize(&prod["class"])
                    .context("Failed to parse product `class`")?;
                let name = prod["name"]
                    .as_str()
                    .ok_or_else(|| anyhow!("product `name` is not a string"))?;

                result.add_product(prod_deg, class, name);
            }
        }

        if !json["self_maps"].is_null() {
            for self_map in json["self_maps"]
                .as_array()
                .ok_or_else(|| anyhow!("`self_maps` field is not an array"))?
            {
                let self_map_deg = Bidegree::s_t(
                    self_map["hom_deg"]
                        .as_i64()
                        .ok_or_else(|| anyhow!("self map `hom_deg` is not an integer"))?
                        as i32,
                    self_map["int_deg"]
                        .as_i64()
                        .ok_or_else(|| anyhow!("self map `int_deg` is not an integer"))?
                        as i32,
                );
                let name = self_map["name"]
                    .as_str()
                    .ok_or_else(|| anyhow!("self map `name` is not a string"))?;

                let json_map_data: Vec<Vec<u32>> =
                    <Vec<Vec<u32>>>::deserialize(&self_map["map_data"])
                        .context("Failed to parse self map `map_data`")?;

                let rows = json_map_data.len();
                let cols = json_map_data[0].len();
                let mut map_data = Matrix::new(result.prime(), rows, cols);
                for (mut map_data_row, json_map_data_row) in
                    map_data.iter_mut().zip(json_map_data.iter())
                {
                    for (c, entry) in json_map_data_row.iter().enumerate() {
                        map_data_row.set_entry(c, *entry);
                    }
                }
                result.add_self_map(self_map_deg, name, map_data);
            }
        }

        Ok(result)
    }
}

impl<CC: ChainComplex> Resolution<CC> {
    pub fn compute_through_stem(&self, b: Bidegree) {
        self.inner
            .compute_through_stem_with_callback(b, |b| self.step_after(b));
    }

    pub fn step_after(&self, b: Bidegree) {
        if b.n() < self.min_degree() {
            return;
        }
        self.sender
            .send(Message {
                recipients: vec![],
                sseq: self.sseq,
                action: Action::from(crate::actions::AddClass {
                    b,
                    num: self.inner.number_of_gens_in_bidegree(b),
                }),
            })
            .unwrap();
        if b.s() > 0 {
            self.compute_filtration_one_products(b);
        }
        self.construct_maps_to_unit(b);
        for product in &self.product_list {
            self.compute_product(b, product);
        }
        self.compute_self_maps(b);
    }

    fn compute_filtration_one_products(&self, target: Bidegree) {
        for (op_name, op) in &self.filtration_one_products {
            let mult = Bidegree::s_t(1, op.degree());
            let source = target - mult;
            if source.n() < self.min_degree() {
                continue;
            }

            let products = self
                .inner
                .filtration_one_product(op.degree(), op.idx(), source)
                .unwrap();
            self.add_structline(op_name, source, mult, true, products);
        }
    }

    pub fn add_structline(
        &self,
        name: &str,
        source_b: Bidegree,
        mult_b: Bidegree,
        left: bool,
        mut product: Vec<Vec<u32>>,
    ) {
        let p = self.prime();

        // Product in Ext is not product in E_2
        if (left && mult_b.s() * source_b.t() % 2 != 0)
            || (!left && mult_b.t() * source_b.s() % 2 != 0)
        {
            for entry in product.iter_mut().flatten() {
                *entry = ((p - 1) * *entry) % p;
            }
        }

        self.sender
            .send(Message {
                recipients: vec![],
                sseq: self.sseq,
                action: Action::from(crate::actions::AddProduct {
                    source_b,
                    mult_b,
                    name: name.to_owned(),
                    product,
                    left,
                }),
            })
            .unwrap();
    }

    pub fn complex(&self) -> Arc<CC> {
        self.inner.target()
    }
}

// Product algorithms
impl<CC: ChainComplex> Resolution<CC> {
    pub fn add_product(&mut self, b: Bidegree, class: Vec<u32>, name: &str) {
        if self.product_names.contains(name) {
            return;
        }

        let name = name.to_string();
        self.product_names.insert(name.clone());

        if let UnitResolution::Some(r) = &self.unit_resolution {
            r.compute_through_stem(b);
        }
        let new_product = Cocycle { b, class, name };

        self.product_list.push(new_product.clone());

        if self.product_list.len() == 1 {
            for b in self.inner.iter_stem() {
                self.construct_maps_to_unit(b);
            }
        }

        if self.inner.has_computed_bidegree(Bidegree::zero()) {
            for b in self.inner.iter_stem() {
                self.compute_product(b, &new_product);
            }
        }
    }

    pub fn unit_resolution(&self) -> &Self {
        match &self.unit_resolution {
            UnitResolution::None => panic!("No unit resolution set"),
            UnitResolution::Own => self,
            UnitResolution::Some(r) => r,
        }
    }

    pub fn unit_resolution_mut(&mut self) -> &mut Self {
        // This diversion is needed to get around weird borrowing issues.
        if matches!(self.unit_resolution, UnitResolution::Own) {
            self
        } else {
            match &mut self.unit_resolution {
                UnitResolution::None => panic!("No unit resolution set"),
                UnitResolution::Own => unreachable!(),
                UnitResolution::Some(r) => r,
            }
        }
    }

    pub fn set_unit_resolution(&mut self, unit_res: Self) {
        assert!(
            self.chain_maps_to_unit_resolution.is_empty(),
            "Cannot change unit resolution after you start computing products"
        );
        for product in &self.product_list {
            unit_res.compute_through_stem(product.b);
        }
        self.unit_resolution = UnitResolution::Some(Box::new(unit_res));
    }

    pub fn set_unit_resolution_self(&mut self) {
        self.unit_resolution = UnitResolution::Own;
    }

    /// Target = result of the product
    /// Source = multiplicand
    fn compute_product(&self, target: Bidegree, elt: &Cocycle) {
        if target.s() < elt.b.s() {
            return;
        }
        let source = target - elt.b;

        if source.n() < self.min_degree() {
            return;
        }

        let source_dim = self.inner.number_of_gens_in_bidegree(source);
        let target_dim = self.inner.number_of_gens_in_bidegree(target);

        let mut products = Vec::with_capacity(source_dim);
        for k in 0..source_dim {
            products.push(Vec::with_capacity(target_dim));

            let f = &self.chain_maps_to_unit_resolution[source.s()][source.t()][k];
            f.extend_through_stem(target);

            let unit_res = self.unit_resolution();
            let output_module = unit_res.module(elt.b.s());

            for l in 0..target_dim {
                let map = f.get_map(target.s());
                let result = map.output(target.t(), l);
                let mut val = 0;
                for i in 0..elt.class.len() {
                    if elt.class[i] != 0 {
                        let idx = output_module.operation_generator_to_index(0, 0, elt.b.t(), i);
                        val += elt.class[i] * result.entry(idx);
                    }
                }
                products[k].push(val % self.prime());
            }
        }
        self.add_structline(&elt.name, source, elt.b, true, products);
    }

    fn construct_maps_to_unit(&self, b: Bidegree) {
        // If there are no products, we return
        if self.product_list.is_empty() {
            return;
        }

        let p = self.prime();
        let s_idx = b.s();

        if s_idx == self.chain_maps_to_unit_resolution.len() {
            self.chain_maps_to_unit_resolution
                .push_checked(OnceBiVec::new(self.min_degree() + b.s()), s_idx);
        }

        if b.t() < self.chain_maps_to_unit_resolution[s_idx].len() {
            return;
        }
        let num_gens = self.inner.number_of_gens_in_bidegree(b);
        let mut maps = Vec::with_capacity(num_gens);

        if num_gens > 0 {
            let mut unit_vector = Matrix::new(p, num_gens, 1);
            for j in 0..num_gens {
                let f = ResolutionHomomorphism::new(
                    format!(
                        "(hom_deg : {s}, int_deg : {t}, idx : {j})",
                        s = b.s(),
                        t = b.t()
                    ),
                    Arc::clone(&self.inner),
                    Arc::clone(&self.unit_resolution().inner),
                    b,
                );
                unit_vector.row_mut(j).set_entry(0, 1);
                f.extend_step(b, Some(&unit_vector));
                unit_vector.row_mut(j).set_to_zero();
                maps.push(f);
            }
        }
        self.chain_maps_to_unit_resolution[s_idx].push_checked(maps, b.t());
    }
}

// Self map algorithms
impl<CC: ChainComplex> Resolution<CC> {
    /// The return value is whether the self map was actually added. If the self map is already
    /// present, we do nothing.
    pub fn add_self_map(&mut self, b: Bidegree, name: &str, map_data: Matrix) -> bool {
        if self.product_names.contains(name) {
            false
        } else {
            self.product_names.insert(name.to_owned());
            self.self_maps.push(SelfMap {
                b,
                name: name.to_owned(),
                map_data,
                map: ResolutionHomomorphism::new(
                    "".to_string(),
                    Arc::clone(&self.inner),
                    Arc::clone(&self.inner),
                    b,
                ),
            });
            true
        }
    }

    /// We compute the products by self maps where the result has degree (s, t).
    fn compute_self_maps(&self, target: Bidegree) {
        for f in &self.self_maps {
            if target.s() < f.b.s() {
                return;
            }
            let source = target - f.b;

            if source.n() < self.min_degree() {
                continue;
            }
            if source.s() == 0 && source.t() == self.min_degree() {
                f.map.extend_step(target, Some(&f.map_data));
            }
            f.map.extend_through_stem(target);

            let source_mod = self.module(source.s());
            let target_mod = self.module(target.s());

            let source_dim = source_mod.number_of_gens_in_degree(source.t());
            let target_dim = target_mod.number_of_gens_in_degree(target.t());

            let mut products = vec![Vec::with_capacity(target_dim); source_dim];

            for j in 0..target_dim {
                let map = f.map.get_map(target.s());
                let result = map.output(target.t(), j);

                #[allow(clippy::needless_range_loop)]
                for k in 0..source_dim {
                    let vector_idx = source_mod.operation_generator_to_index(0, 0, source.t(), k);
                    products[k].push(result.entry(vector_idx));
                }
            }
            self.add_structline(&f.name, source, f.b, false, products);
        }
    }
}

impl<CC: ChainComplex> Resolution<CC> {
    pub fn algebra(&self) -> Arc<<CC::Module as Module>::Algebra> {
        self.complex().algebra()
    }

    pub fn prime(&self) -> ValidPrime {
        self.inner.prime()
    }

    pub fn module(
        &self,
        homological_degree: i32,
    ) -> Arc<FreeModule<<CC::Module as Module>::Algebra>> {
        self.inner.module(homological_degree)
    }

    pub fn min_degree(&self) -> i32 {
        self.complex().min_degree()
    }

    pub fn differential(
        &self,
        s: i32,
    ) -> Arc<FreeModuleHomomorphism<FreeModule<<CC::Module as Module>::Algebra>>> {
        self.inner.differential(s)
    }
}
