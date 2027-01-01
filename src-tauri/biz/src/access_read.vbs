' Read every table of an Access file with ADODB + ACE and write it as text (UTF-16). Read only.
' cscript //nologo //b access_read.vbs <access file> <output file>
' T<name> / C<tab separated columns> / R<tab separated values>. Value: n | s<text> | i<number> | f<number> | g<number>+<rest> | k<as g>: times 1024 | j<as g>: divided by 2^60 | d<iso> | x<hex>
Option Explicit
Dim conn, rs, out, fso, engine, names(), count, i, where
SetLocale 1033
where = ""
' cscript ends with 0 even after a runtime error, so catch it here and tell the reason
On Error Resume Next
Main
If Err.Number <> 0 Then
    WScript.StdErr.WriteLine Ascii(where & Err.Description & " (" & Hex(Err.Number) & ")")
    WScript.Quit 2
End If
WScript.Quit 0

Sub Main()
    Set fso = CreateObject("Scripting.FileSystemObject")
    Set conn = Connect(WScript.Arguments(0))
    Set out = fso.CreateTextFile(WScript.Arguments(1), True, True)
    out.WriteLine "E" & engine
    count = 0
    Set rs = conn.OpenSchema(20)
    Do Until rs.EOF
        If rs.Fields("TABLE_TYPE").Value = "TABLE" Then
            If Left(rs.Fields("TABLE_NAME").Value, 4) <> "MSys" Then
                ReDim Preserve names(count)
                names(count) = rs.Fields("TABLE_NAME").Value
                count = count + 1
            End If
        End If
        rs.MoveNext
    Loop
    rs.Close
    For i = 0 To count - 1
        Dump names(i)
    Next
    out.WriteLine "Z"
    out.Close
    conn.Close
End Sub

Function Connect(path)
    Dim p, c, why
    why = ""
    For Each p In Array("Microsoft.ACE.OLEDB.16.0", "Microsoft.ACE.OLEDB.15.0", "Microsoft.ACE.OLEDB.12.0")
        Set c = CreateObject("ADODB.Connection")
        c.Mode = 1
        On Error Resume Next
        c.Open "Provider=" & p & ";Data Source=""" & path & """;"
        If Err.Number = 0 Then
            On Error GoTo 0
            engine = p
            Set Connect = c
            Exit Function
        End If
        ' 3706: this provider is not installed
        If Err.Number = 3706 Or Err.Number = -2147221164 Then
            If why = "" Then why = "NOENGINE"
        Else
            why = p & ": " & Err.Description
        End If
        Err.Clear
        On Error GoTo 0
        If why <> "" And why <> "NOENGINE" Then Exit For
    Next
    WScript.StdErr.WriteLine Ascii(why)
    WScript.Quit 2
End Function

Sub Dump(name)
    Dim r, f, line, types(), n, rows, x, y
    where = name & ": "
    Set r = CreateObject("ADODB.Recordset")
    r.Open "SELECT * FROM [" & name & "]", conn, 0, 1
    out.WriteLine "T" & Escape1(name)
    n = r.Fields.Count
    ReDim types(n)
    line = ""
    For x = 0 To n - 1
        types(x) = r.Fields(x).Type
        If x > 0 Then line = line & vbTab
        line = line & Escape1(r.Fields(x).Name)
    Next
    out.WriteLine "C" & line
    Do Until r.EOF
        rows = r.GetRows(500)
        For y = 0 To UBound(rows, 2)
            line = ""
            For x = 0 To n - 1
                If x > 0 Then line = line & vbTab
                line = line & Show(rows(x, y), types(x))
            Next
            out.WriteLine "R" & line
        Next
    Loop
    r.Close
End Sub

Function Show(v, kind)
    If IsNull(v) Or IsEmpty(v) Then
        Show = "n"
        Exit Function
    End If
    If kind = 72 Then
        Show = "s" & Replace(Replace(v, "{", ""), "}", "")
        Exit Function
    End If
    Select Case VarType(v)
        Case 2, 3, 17, 20
            Show = "i" & CStr(v)
        Case 11
            If v Then Show = "i1" Else Show = "i0"
        Case 4, 5
            ' CStr keeps 15 digits. The rest is sent apart, so that no digit is lost
            v = CDbl(v)
            ' At the ends of the range the 15 digits overflow or vanish, so scale by a power of two first
            If Abs(v) > 1E+300 Then
                Show = "k" & Digits(v / 1024)
            ElseIf v <> 0 And Abs(v) < 1E-290 Then
                Show = "j" & Digits(v * (2 ^ 60))
            Else
                Show = Digits(v)
            End If
        Case 6, 14
            Show = "f" & CStr(v)
        Case 7
            Show = "d" & Two(Year(v), 4) & "-" & Two(Month(v), 2) & "-" & Two(Day(v), 2) & "T" & Two(Hour(v), 2) & ":" & Two(Minute(v), 2) & ":" & Two(Second(v), 2)
        Case 8
            Show = "s" & Escape1(v)
        Case 8209
            Show = "x" & Hex1(v)
        Case Else
            Show = "s" & Escape1(CStr(v))
    End Select
End Function

Function Digits(v)
    Dim a
    a = CDbl(CStr(v))
    If a = v Then Digits = "f" & CStr(v) Else Digits = "g" & CStr(v) & "+" & CStr(v - a)
End Function

Function Two(n, width)
    Two = Right("0000" & n, width)
End Function

Function Escape1(s)
    Escape1 = Replace(Replace(Replace(Replace(s, "\", "\\"), vbTab, "\t"), vbCr, "\r"), vbLf, "\n")
End Function

Function Hex1(v)
    Dim node
    Set node = CreateObject("MSXML2.DOMDocument.6.0").createElement("b")
    node.dataType = "bin.hex"
    node.nodeTypedValue = v
    Hex1 = node.text
End Function

' The error text may be Japanese. Send it as \uXXXX so that the code page does not matter
Function Ascii(s)
    Dim k, c, t
    For k = 1 To Len(s)
        c = AscW(Mid(s, k, 1)) And &HFFFF&
        If c >= 32 And c < 127 Then t = t & ChrW(c) Else t = t & "\u" & Right("0000" & Hex(c), 4)
    Next
    Ascii = t
End Function
