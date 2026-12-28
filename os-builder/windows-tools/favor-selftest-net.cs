using System; using System.Drawing; using System.IO; using System.Linq; using System.Net; using System.Net.Http; using System.Threading.Tasks; using System.Windows.Forms; using System.Xml.Linq; using System.Diagnostics; using System.Security.Cryptography; using System.Text; using System.Management; using System.ServiceProcess;
class P {
 static void T(string n, Func<string> f){ try { Console.WriteLine("PASS net."+n+": "+f()); } catch(Exception e){ while(e.InnerException!=null) e=e.InnerException; Console.WriteLine("FAIL net."+n+": "+e.GetType().Name+" "+e.Message.Split('\n')[0]); } }
 [STAThread] static void Main(){
  T("runtime",()=>Environment.Version+" os "+Environment.OSVersion.Version+" "+(Type.GetType("Mono.Runtime")!=null?"mono":"ms"));
  T("linq-xml",()=>XElement.Parse("<a><b v='1'/><b v='2'/></a>").Elements("b").Sum(x=>(int)x.Attribute("v")).ToString());
  T("async",()=>Task.Run(async()=>{await Task.Delay(20);return "ok";}).Result);
  T("crypto",()=>BitConverter.ToString(SHA256.Create().ComputeHash(Encoding.UTF8.GetBytes("a"))).Substring(0,8));
  T("process",()=>{var p=Process.Start(new ProcessStartInfo("cmd.exe","/c echo hi"){RedirectStandardOutput=true,UseShellExecute=false});var s=p.StandardOutput.ReadToEnd();p.WaitForExit();return s.Trim();});
  T("wmi",()=>{foreach(ManagementObject o in new ManagementObjectSearcher("select Version from Win32_OperatingSystem").Get()) return (string)o["Version"]; return "none";});
  T("services",()=>ServiceController.GetServices().Length+" services");
  T("winforms",()=>{using(var f=new Form{Text="t",Width=300,Height=200,ShowInTaskbar=false,Opacity=0.01}){var g=new DataGridView{Dock=DockStyle.Fill};g.Columns.Add("a","A");g.Rows.Add("x");f.Controls.Add(g);f.Shown+=(s,e)=>f.Close();Application.EnableVisualStyles();Application.Run(f);return "form shown";}});
  T("gdiplus",()=>{using(var b=new Bitmap(50,20))using(var g=Graphics.FromImage(b)){g.DrawString("Тест",SystemFonts.DefaultFont,Brushes.Red,0,0);var m=new MemoryStream();b.Save(m,System.Drawing.Imaging.ImageFormat.Png);return m.Length+" bytes";}});
  T("wpf",()=>{var a=System.Reflection.Assembly.Load("PresentationFramework, Version=4.0.0.0, Culture=neutral, PublicKeyToken=31bf3856ad364e35");var w=Activator.CreateInstance(a.GetType("System.Windows.Window"));dynamic d=w;d.Width=200;d.Height=100;d.Opacity=0.01;d.ShowInTaskbar=false;d.Show();d.Close();return "window shown";});
 }}
