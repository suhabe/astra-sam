//! RGB transforms in Rust. Fixed-point filter weights mirror Pillow's 8-bit
//! bilinear/Lanczos pipeline. libjpeg provides baseline JPEG quality 80.
use anyhow::{ensure, Result};
use std::{ffi::c_void, ptr, slice};

pub const MAX_PIXELS: usize = 178_956_970;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgb {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}
impl Rgb {
    pub fn new(w: usize, h: usize, data: Vec<u8>) -> Result<Self> {
        ensure!(w > 0 && h > 0 && w <= MAX_PIXELS / h, "Invalid image dimensions");
        ensure!(data.len() == w * h * 3, "Invalid RGB length");
        Ok(Self { w, h, data })
    }
    pub fn crop(&self, x: usize, y: usize, w: usize, h: usize) -> Result<Self> {
        ensure!(w > 0 && h > 0 && x <= self.w && y <= self.h && w <= self.w-x && h <= self.h-y, "Invalid crop");
        let mut data = Vec::with_capacity(w*h*3);
        for row in y..y+h {
            let i = (row*self.w+x)*3;
            data.extend_from_slice(&self.data[i..i+w*3]);
        }
        Self::new(w,h,data)
    }
    pub fn rotate(self, angle: i64) -> Result<Self> {
        if angle == 0 { return Ok(self); }
        let (w,h) = if angle == 180 { (self.w,self.h) } else { (self.h,self.w) };
        let mut data = vec![0;w*h*3];
        for y in 0..h { for x in 0..w {
            let (sx,sy) = match angle {
                90 => (self.w-1-y,x),
                180 => (self.w-1-x,self.h-1-y),
                270 => (y,self.h-1-x),
                _ => anyhow::bail!("Invalid rotation"),
            };
            let i=(sy*self.w+sx)*3; let j=(y*w+x)*3;
            data[j..j+3].copy_from_slice(&self.data[i..i+3]);
        }}
        Self::new(w,h,data)
    }
    pub fn resize(self,w:usize,h:usize,filter:Filter)->Result<Self> {
        ensure!(w>0 && h>0 && w<=MAX_PIXELS/h,"Invalid image dimensions");
        let mut src=self;
        if src.w!=w {
            ensure!(w<=MAX_PIXELS/src.h,"Intermediate resize too large");
            let weights=coefficients(src.w,w,filter);
            let mut dst=vec![0;w*src.h*3];
            for y in 0..src.h { for (x,(first,coefs)) in weights.iter().enumerate() { for c in 0..3 {
                let s=coefs.iter().enumerate().fold(ROUND, |a,(i,&k)| a+k*src.data[(y*src.w+*first+i)*3+c] as i64);
                dst[(y*w+x)*3+c]=clip(s);
            }}}
            src=Self::new(w,src.h,dst)?;
        }
        if src.h!=h {
            let weights=coefficients(src.h,h,filter);
            let mut dst=vec![0;w*h*3];
            for (y,(first,coefs)) in weights.iter().enumerate() { for x in 0..w { for c in 0..3 {
                let s=coefs.iter().enumerate().fold(ROUND, |a,(i,&k)| a+k*src.data[((*first+i)*w+x)*3+c] as i64);
                dst[(y*w+x)*3+c]=clip(s);
            }}}
            src=Self::new(w,h,dst)?;
        }
        Ok(src)
    }
}
const PRECISION:u32=22;
const ROUND:i64=1<<(PRECISION-1);
fn clip(v:i64)->u8 {(v>>PRECISION).clamp(0,255) as u8}
#[derive(Clone, Copy)]
pub enum Filter { Bilinear,Lanczos }
impl Filter {
    fn support(self)->f64 { match self { Self::Bilinear=>1.0,Self::Lanczos=>3.0 } }
    fn eval(self,x:f64)->f64 {
        fn sinc(x:f64)->f64 { if x==0.0 {1.0} else {let p=x*std::f64::consts::PI;p.sin()/p} }
        match self {
            Self::Bilinear=>(1.0-x.abs()).max(0.0),
            Self::Lanczos=>if (-3.0..3.0).contains(&x) {sinc(x)*sinc(x/3.0)} else {0.0},
        }
    }
}
fn coefficients(input:usize,output:usize,f:Filter)->Vec<(usize,Vec<i64>)> {
    let scale=input as f64/output as f64;
    let filter_scale=scale.max(1.0); let support=f.support()*filter_scale;
    (0..output).map(|i| {
        let center=(i as f64+0.5)*scale;
        let first=((center-support+0.5) as isize).max(0) as usize;
        let end=((center+support+0.5) as usize).min(input);
        let mut ws:Vec<f64>=(first..end).map(|j|f.eval((j as f64-center+0.5)*(1.0/filter_scale))).collect();
        let sum:f64=ws.iter().sum();
        if sum!=0.0 { for w in &mut ws {*w/=sum;} }
        (first,ws.into_iter().map(|w|(w*((1_i64<<PRECISION) as f64)).round() as i64).collect())
    }).collect()
}
extern "C" {
    fn astra_jpeg_encode(rgb:*const u8,w:u32,h:u32,out:*mut *mut u8,len:*mut usize)->i32;
    fn astra_jpeg_decode(data:*const u8,len:usize,out:*mut *mut u8,w:*mut u32,h:*mut u32,out_len:*mut usize)->i32;
    fn astra_jpeg_free(p:*mut c_void);
}
struct Foreign(*mut u8);
impl Drop for Foreign { fn drop(&mut self) { unsafe { astra_jpeg_free(self.0.cast()); } } }
pub fn jpeg(rgb:&Rgb)->Result<Vec<u8>> {
    let mut p=ptr::null_mut(); let mut n=0;
    let rc=unsafe { astra_jpeg_encode(rgb.data.as_ptr(),rgb.w.try_into()?,rgb.h.try_into()?,&mut p,&mut n) };
    let allocation=Foreign(p);
    ensure!(rc==0 && !allocation.0.is_null() && n>0,"JPEG encode failed");
    Ok(unsafe {slice::from_raw_parts(allocation.0,n)}.to_vec())
}
pub fn decode(data:&[u8])->Result<Rgb> {
    if data.starts_with(&[0xff,0xd8]) {
        let (mut p,mut w,mut h,mut n)=(ptr::null_mut(),0,0,0);
        let rc=unsafe {astra_jpeg_decode(data.as_ptr(),data.len(),&mut p,&mut w,&mut h,&mut n)};
        let allocation=Foreign(p);
        ensure!(rc==0 && !allocation.0.is_null() && n>0,"JPEG decode failed");
        return Rgb::new(w as usize,h as usize,unsafe {slice::from_raw_parts(allocation.0,n)}.to_vec());
    }
    let im=image::load_from_memory_with_format(data,image::ImageFormat::Png)?.to_rgb8();
    Rgb::new(im.width() as usize,im.height() as usize,im.into_raw())
}
