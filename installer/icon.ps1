$ErrorActionPreference='Stop'
Add-Type -TypeDefinition @"
using System;
using System.IO;
public static class LauncherLogo {
 static int[][] poly={new[]{2,8,16,0,30,8,24,12,16,7,8,12,2,15},new[]{2,8,8,12,8,20,16,25,16,32,2,24},new[]{16,25,24,20,24,18,15,18,15,13,30,13,30,24,16,32},new[]{16,25,30,17,30,24,16,32}};
 static int[] rgb={0x76fbe0,0x32d4b8,0x45ebc4,0x17b3ba};
 static int color(double x,double y){
 for(int k=3;k>=0;k--){
 var v=poly[k];bool inside=false;
 for(int i=0,j=v.Length-2;i<v.Length;j=i,i+=2)
 if((v[i+1]>y)!=(v[j+1]>y)&&x<(v[j]-v[i])*(y-v[i+1])/(v[j+1]-v[i+1])+v[i])inside=!inside;
 if(inside)return rgb[k];
 }
 return 0;
 }
 public static void Build(string path){
 int[] sizes={16,20,24,32,40,48,64,96,128,256};
 using(var w=new BinaryWriter(File.Create(path))){
 w.Write((short)0);w.Write((short)1);w.Write((short)sizes.Length);
 int offset=6+16*sizes.Length;
 foreach(int n in sizes){
 w.Write((byte)n);w.Write((byte)n);w.Write((short)0);w.Write((short)1);w.Write((short)32);
 int len=40+n*n*4+((n+31)/32)*4*n;
 w.Write(len);w.Write(offset);offset+=len;
 }
 foreach(int n in sizes){
 w.Write(40);w.Write(n);w.Write(2*n);w.Write((short)1);w.Write((short)32);w.Write(new byte[24]);
 for(int y=n-1;y>=0;y--)for(int x=0;x<n;x++){
 int r=0,g=0,b=0,a=0;
 for(int i=0;i<8;i++)for(int j=0;j<8;j++){
 int c=color((x+(i+.5)/8)*32/n,(y+(j+.5)/8)*32/n);
 if(c>0){r+=c>>16;g+=(c>>8)&255;b+=c&255;a++;}
 }
 if(a==0)w.Write(0);
 else{w.Write((byte)(b/a));w.Write((byte)(g/a));w.Write((byte)(r/a));w.Write((byte)((a*255+32)/64));}
 }
 w.Write(new byte[((n+31)/32)*4*n]);
 }
 }
 }
}
"@
[LauncherLogo]::Build((Join-Path $PSScriptRoot 'GameCompress.ico'))
